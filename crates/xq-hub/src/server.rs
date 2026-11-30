//! 匹配服务端：accept 循环、排队状态与配对握手。
//!
//! 每个连接一个线程；排队状态由 [`Mutex`] 保护。hub 只做撮合：
//! 把先到者定为房主、后到者定为客户端，交换房主监听地址后即关闭连接，
//! 后续对局由两端直连，hub 不转发任何棋谱。

use std::collections::VecDeque;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::protocol::{HubMessage, HubRole, read_message, write_message};

/// 默认等待房主上报监听端口的时间。
pub const DEFAULT_HOST_READY_TIMEOUT: Duration = Duration::from_secs(10);
/// 默认在队列中等待配对的时间。
pub const DEFAULT_QUEUE_TIMEOUT: Duration = Duration::from_secs(60);
/// accept 循环在非阻塞监听器上轮询的间隔。
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// hub 的可调超时。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HubConfig {
    /// 房主被指派后上报监听端口的最长等待时间。
    pub host_ready_timeout: Duration,
    /// 单个连接在队列中等待配对的最长时间。
    pub queue_timeout: Duration,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            host_ready_timeout: DEFAULT_HOST_READY_TIMEOUT,
            queue_timeout: DEFAULT_QUEUE_TIMEOUT,
        }
    }
}

/// 匹配服务端。
pub struct HubServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    config: HubConfig,
}

impl HubServer {
    /// 用默认超时绑定地址，例如 `"0.0.0.0:9528"`；端口 `0` 表示由系统分配。
    pub fn bind(addr: impl ToSocketAddrs) -> io::Result<Self> {
        Self::bind_with_config(addr, HubConfig::default())
    }

    /// 用自定义超时绑定地址，超时值主要用于测试注入。
    pub fn bind_with_config(addr: impl ToSocketAddrs, config: HubConfig) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        // 非阻塞监听让关闭标志可以在 accept 阻塞时生效。
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            config,
        })
    }

    /// 返回实际监听的地址，便于打印给客户端。
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local_addr)
    }

    /// 启动后台 accept 循环。
    pub fn spawn(self) -> HubHandle {
        let Self {
            listener,
            local_addr,
            config,
        } = self;
        let shutdown = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            config,
            waiting_direct: Mutex::new(VecDeque::new()),
            waiting_relay: Mutex::new(VecDeque::new()),
            next_room: AtomicU64::new(1),
        });
        let loop_shutdown = Arc::clone(&shutdown);
        let accept_loop = thread::spawn(move || accept_loop(listener, shared, loop_shutdown));
        HubHandle {
            local_addr,
            shutdown,
            accept_loop: Some(accept_loop),
        }
    }
}

/// 匹配服务的后台句柄。
pub struct HubHandle {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    accept_loop: Option<JoinHandle<()>>,
}

impl HubHandle {
    /// 返回监听地址。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 停止接受新连接并等待 accept 线程退出。
    ///
    /// 已建立的连接由各自的线程在超时后自然结束，这里不做强制终止。
    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(accept_loop) = self.accept_loop.take() {
            let _ = accept_loop.join();
        }
    }
}

impl Drop for HubHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

/// 进程内共享的配对状态。
struct Shared {
    config: HubConfig,
    /// 需要直连的等待者，队首即下一任房主。
    waiting_direct: Mutex<VecDeque<Waiter>>,
    /// 需要 hub 中继的等待者，队首即下一任房主。
    waiting_relay: Mutex<VecDeque<Waiter>>,
    next_room: AtomicU64,
}

/// 一名已在队列中等待的客户端。
struct Waiter {
    /// hub 看到的对端 IP，用于拼出直连地址。
    peer_ip: IpAddr,
    /// 通知其已被选为房主。
    notify: Sender<HostAssignment>,
}

/// 第二名到达后发给房主线程的配对通知。
enum HostAssignment {
    /// 直连模式：房主上报监听端口。
    Direct {
        /// 房间号。
        room: String,
        /// 客户端 IP，由房主在 `paired` 中获知。
        client_ip: IpAddr,
        /// 房主回传监听端口或失败原因。
        port: Sender<Result<u16, String>>,
    },
    /// 中继模式：房主把连接交给客户端线程，由其双向转发字节。
    Relay {
        /// 房间号。
        room: String,
        /// 房主连接（读缓冲 + 写端）。
        streams: Sender<Result<RelayStreams, String>>,
    },
}

/// 中继模式下从房主线程移交的连接。
struct RelayStreams {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

/// 配对后在客户端线程侧等待的类型。
enum Pending {
    Direct {
        room: String,
        host_ip: IpAddr,
        port: Receiver<Result<u16, String>>,
    },
    Relay {
        room: String,
        streams: Receiver<Result<RelayStreams, String>>,
    },
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                // 监听器是非阻塞的，接入的流需要显式改回阻塞模式。
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                let shared = Arc::clone(&shared);
                thread::spawn(move || handle_connection(stream, peer, shared));
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => thread::sleep(ACCEPT_POLL_INTERVAL),
            Err(_) => break,
        }
    }
}

fn handle_connection(stream: TcpStream, peer: SocketAddr, shared: Arc<Shared>) {
    let _ = stream.set_read_timeout(Some(shared.config.queue_timeout));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);

    let first = match read_message(&mut reader) {
        Ok(message) => message,
        Err(err) => {
            let message = format!("读取首条消息失败：{err}");
            let _ = write_message(&mut writer, &HubMessage::Error { message });
            return;
        }
    };

    match first {
        HubMessage::Queue { relay, .. } => handle_queue(reader, writer, peer.ip(), relay, &shared),
        other => {
            let message = format!("首条消息必须是 queue，实际收到 {other:?}");
            let _ = write_message(&mut writer, &HubMessage::Error { message });
        }
    }
}

/// 处理一条已发送 `queue` 的连接：要么认领队首房主成为客户端，要么自己入队等待。
fn handle_queue(
    reader: BufReader<TcpStream>,
    mut writer: TcpStream,
    client_ip: IpAddr,
    relay: bool,
    shared: &Shared,
) {
    let (notify_tx, notify_rx) = mpsc::channel();
    let queue = if relay {
        &shared.waiting_relay
    } else {
        &shared.waiting_direct
    };
    let matched = {
        // 在同一把锁内完成「取队首」或「自己入队」，避免两名同时到达者都入队。
        let mut waiting = queue.lock().expect("排队锁可用");
        let mut matched = None;
        while let Some(waiter) = waiting.pop_front() {
            let room = next_room(shared);
            if relay {
                let (streams, streams_rx) = mpsc::channel();
                let assignment = HostAssignment::Relay {
                    room: room.clone(),
                    streams,
                };
                if waiter.notify.send(assignment).is_ok() {
                    matched = Some(Pending::Relay {
                        room,
                        streams: streams_rx,
                    });
                    break;
                }
            } else {
                let (port, port_rx) = mpsc::channel();
                let assignment = HostAssignment::Direct {
                    room: room.clone(),
                    client_ip,
                    port,
                };
                if waiter.notify.send(assignment).is_ok() {
                    matched = Some(Pending::Direct {
                        room,
                        host_ip: waiter.peer_ip,
                        port: port_rx,
                    });
                    break;
                }
            }
            // 房主已超时离线，继续寻找下一名等待者。
        }
        if matched.is_none() {
            waiting.push_back(Waiter {
                peer_ip: client_ip,
                notify: notify_tx,
            });
        }
        matched
    };

    match matched {
        Some(Pending::Direct {
            room,
            host_ip,
            port,
        }) => run_client(&mut writer, &room, host_ip, &port, shared),
        Some(Pending::Relay { room, streams }) => {
            run_relay_client(reader, writer, &room, &streams, shared);
        }
        None if relay => run_relay_host(reader, writer, notify_rx, shared),
        None => run_host(reader, writer, notify_rx, shared),
    }
}

/// 客户端侧：等待房主上报端口，随后下发房主地址。
fn run_client(
    writer: &mut TcpStream,
    room: &str,
    host_ip: IpAddr,
    ready: &Receiver<Result<u16, String>>,
    shared: &Shared,
) {
    let assigned = HubMessage::Assigned {
        room: room.to_owned(),
        role: HubRole::Client,
    };
    if write_message(writer, &assigned).is_err() {
        return;
    }

    // 房主线程会按 host_ready_timeout 自行超时并回报，这里只留少量余量。
    let wait = shared.config.host_ready_timeout + Duration::from_secs(1);
    match ready.recv_timeout(wait) {
        Ok(Ok(port)) => {
            let peer = SocketAddr::new(host_ip, port).to_string();
            let paired = HubMessage::Paired {
                room: room.to_owned(),
                role: HubRole::Client,
                peer,
            };
            let _ = write_message(writer, &paired);
        }
        Ok(Err(message)) => {
            let _ = write_message(writer, &HubMessage::Error { message });
        }
        Err(_) => {
            let message = "等待房主上报监听端口超时".to_owned();
            let _ = write_message(writer, &HubMessage::Error { message });
        }
    }
}

/// 房主侧（直连）：等待配对通知，收到后索取监听端口并回告客户端地址。
fn run_host(
    mut reader: BufReader<TcpStream>,
    mut writer: TcpStream,
    notify: Receiver<HostAssignment>,
    shared: &Shared,
) {
    let assignment = match notify.recv_timeout(shared.config.queue_timeout) {
        Ok(assignment) => assignment,
        Err(_) => {
            let message = "匹配超时：暂时没有其他玩家".to_owned();
            let _ = write_message(&mut writer, &HubMessage::Error { message });
            return;
        }
    };
    let HostAssignment::Direct {
        room,
        client_ip,
        port,
    } = assignment
    else {
        return;
    };

    let assigned = HubMessage::Assigned {
        room: room.clone(),
        role: HubRole::Host,
    };
    if write_message(&mut writer, &assigned).is_err() {
        let _ = port.send(Err("房主连接已断开".to_owned()));
        return;
    }

    if let Err(err) = reader
        .get_ref()
        .set_read_timeout(Some(shared.config.host_ready_timeout))
    {
        let message = format!("设置房主读取超时失败：{err}");
        let _ = write_message(
            &mut writer,
            &HubMessage::Error {
                message: message.clone(),
            },
        );
        let _ = port.send(Err(message));
        return;
    }

    match read_message(&mut reader) {
        Ok(HubMessage::HostReady {
            room: ready_room,
            port: local_port,
        }) if ready_room == room => {
            let _ = port.send(Ok(local_port));
            let paired = HubMessage::Paired {
                room,
                role: HubRole::Host,
                peer: client_ip.to_string(),
            };
            let _ = write_message(&mut writer, &paired);
        }
        Ok(other) => {
            let message = format!("期望 host_ready，实际收到 {other:?}");
            let _ = write_message(
                &mut writer,
                &HubMessage::Error {
                    message: message.clone(),
                },
            );
            let _ = port.send(Err(message));
        }
        Err(err) => {
            let message = host_ready_error(&err);
            let _ = write_message(
                &mut writer,
                &HubMessage::Error {
                    message: message.clone(),
                },
            );
            let _ = port.send(Err(message));
        }
    }
}

/// 房主侧（中继）：只领取房间号，然后把连接交给客户端线程双向转发。
fn run_relay_host(
    reader: BufReader<TcpStream>,
    mut writer: TcpStream,
    notify: Receiver<HostAssignment>,
    shared: &Shared,
) {
    let assignment = match notify.recv_timeout(shared.config.queue_timeout) {
        Ok(assignment) => assignment,
        Err(_) => {
            let message = "匹配超时：暂时没有其他玩家".to_owned();
            let _ = write_message(&mut writer, &HubMessage::Error { message });
            return;
        }
    };
    let HostAssignment::Relay { room, streams } = assignment else {
        return;
    };
    let assigned = HubMessage::Assigned {
        room,
        role: HubRole::Host,
    };
    if write_message(&mut writer, &assigned).is_err() {
        let _ = streams.send(Err("房主连接已断开".to_owned()));
        return;
    }
    // 进入中继后由对局协议接管，必须清除匹配阶段的读超时。
    let _ = reader.get_ref().set_read_timeout(None);
    let _ = streams.send(Ok(RelayStreams { reader, writer }));
}

/// 客户端侧（中继）：领取房主连接，通知双方已配对，然后双向转发字节。
fn run_relay_client(
    reader: BufReader<TcpStream>,
    mut writer: TcpStream,
    room: &str,
    streams: &Receiver<Result<RelayStreams, String>>,
    shared: &Shared,
) {
    let assigned = HubMessage::Assigned {
        room: room.to_owned(),
        role: HubRole::Client,
    };
    if write_message(&mut writer, &assigned).is_err() {
        return;
    }

    let wait = shared.config.host_ready_timeout + Duration::from_secs(1);
    let mut streams = match streams.recv_timeout(wait) {
        Ok(Ok(streams)) => streams,
        Ok(Err(message)) => {
            let _ = write_message(&mut writer, &HubMessage::Error { message });
            return;
        }
        Err(_) => {
            let message = "等待房主中继超时".to_owned();
            let _ = write_message(&mut writer, &HubMessage::Error { message });
            return;
        }
    };

    let host_paired = HubMessage::Paired {
        room: room.to_owned(),
        role: HubRole::Host,
        peer: String::new(),
    };
    if write_message(&mut streams.writer, &host_paired).is_err() {
        return;
    }
    let client_paired = HubMessage::Paired {
        room: room.to_owned(),
        role: HubRole::Client,
        peer: String::new(),
    };
    if write_message(&mut writer, &client_paired).is_err() {
        return;
    }

    // 对局协议接管：清除匹配阶段设置的读超时。
    let _ = reader.get_ref().set_read_timeout(None);
    let _ = streams.writer.set_read_timeout(None);
    relay_bytes(streams.reader, writer, reader, streams.writer);
}

/// 双向转发两端字节；任一方向结束时半关闭对应写端，另一方向继续。
fn relay_bytes(
    mut host_reader: BufReader<TcpStream>,
    mut client_writer: TcpStream,
    mut client_reader: BufReader<TcpStream>,
    mut host_writer: TcpStream,
) {
    let forward = thread::spawn(move || {
        copy_stream(&mut client_reader, &mut host_writer);
    });
    copy_stream(&mut host_reader, &mut client_writer);
    let _ = forward.join();
}

fn copy_stream(reader: &mut impl Read, writer: &mut TcpStream) {
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if writer.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let _ = writer.shutdown(Shutdown::Write);
}

fn host_ready_error(err: &io::Error) -> String {
    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
        "等待房主上报监听端口超时".to_owned()
    } else {
        format!("等待房主上报监听端口失败：{err}")
    }
}

fn next_room(shared: &Shared) -> String {
    let id = shared.next_room.fetch_add(1, Ordering::Relaxed);
    format!("room-{id}")
}
