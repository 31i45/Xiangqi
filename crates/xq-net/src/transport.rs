//! 阻塞式 TCP 传输：一条连接一个 `Connection`，按行收发 JSON。
//!
//! 同时提供可替换的 [`Transport`] 抽象：生产环境用 [`Connection`]，
//! 确定性测试可用不依赖线程与套接字的 [`MemoryTransport`]。

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::error::NetError;
use crate::message::Message;

/// 单行协议消息的字节上限（含结尾换行）。
///
/// 超过该上限的输入不再继续缓冲，读取端返回 [`NetError::MessageTooLarge`]，
/// 并应直接断开连接而不尝试恢复。
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// 一条消息双向传输通道。
///
/// 握手与对局流程只依赖该抽象，便于在同一份逻辑上替换真实 TCP 与内存通道。
pub trait Transport {
    /// 发送一条消息并立即写出。
    fn send(&mut self, message: &Message) -> Result<(), NetError>;

    /// 阻塞接收一条消息；对端关闭时返回 [`NetError::Disconnected`]，
    /// 读超时返回 [`NetError::Timeout`]。
    fn recv(&mut self) -> Result<Message, NetError>;
}

/// 一条已建立的 TCP 连接。
///
/// 读端持有 `BufReader` 以便正确处理半包/粘包，写端是同一套接字的克隆。
pub struct Connection {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Connection {
    /// 用已有的 TCP 流构造连接。
    fn from_stream(stream: TcpStream) -> Result<Self, NetError> {
        let writer = stream.try_clone()?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
        })
    }

    /// 用已建立的 TCP 流构造对局连接。
    ///
    /// 会恢复阻塞模式并清除读超时，适合把 hub 中继或匹配阶段拿到的连接
    /// 交给对局层使用。
    pub fn from_tcp(stream: TcpStream) -> Result<Self, NetError> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(None)?;
        Self::from_stream(stream)
    }

    /// 发送一条消息并立即 flush。
    pub fn send(&mut self, message: &Message) -> Result<(), NetError> {
        let line = message.encode()?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// 接收一条消息；对端正常关闭时返回 [`NetError::Disconnected`]。
    ///
    /// 单行最多读取 [`MAX_MESSAGE_BYTES`] 字节：对端发送不带换行的超长数据时
    /// 返回 [`NetError::MessageTooLarge`]，调用方应直接断开连接，不做恢复。
    ///
    /// 若连接设置了读超时且超时内没有收到任何数据，返回 [`NetError::Timeout`]；
    /// 是否重连由上层根据静默时长决定。
    pub fn recv(&mut self) -> Result<Message, NetError> {
        let mut line = String::new();
        let read = self
            .reader
            .by_ref()
            .take((MAX_MESSAGE_BYTES as u64) + 1)
            .read_line(&mut line)
            .map_err(|err| match err.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => NetError::Timeout,
                _ => NetError::Io(err),
            })?;
        if read == 0 {
            return Err(NetError::Disconnected);
        }
        if read > MAX_MESSAGE_BYTES {
            return Err(NetError::MessageTooLarge {
                limit: MAX_MESSAGE_BYTES,
            });
        }
        Message::decode(&line)
    }

    /// 返回对端地址。
    pub fn peer_addr(&self) -> Result<SocketAddr, NetError> {
        Ok(self.reader.get_ref().peer_addr()?)
    }

    /// 设置读超时；`None` 表示一直阻塞。
    ///
    /// 握手阶段可用它避免半开连接无限期占用重连窗口，握手完成后应清除。
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), NetError> {
        self.reader.get_ref().set_read_timeout(timeout)?;
        Ok(())
    }

    /// 设置阻塞模式。
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), NetError> {
        self.reader.get_ref().set_nonblocking(nonblocking)?;
        Ok(())
    }

    /// 克隆一条独立的连接，用于分别读写。
    ///
    /// 克隆只复制底层套接字，不会带走原连接已缓冲但尚未消费的字节。
    pub fn try_clone(&self) -> Result<Self, NetError> {
        Ok(Self {
            reader: BufReader::new(self.reader.get_ref().try_clone()?),
            writer: self.writer.try_clone()?,
        })
    }
}

impl Transport for Connection {
    fn send(&mut self, message: &Message) -> Result<(), NetError> {
        Connection::send(self, message)
    }

    fn recv(&mut self) -> Result<Message, NetError> {
        Connection::recv(self)
    }
}

/// 基于 `std::sync::mpsc` 的内存传输，用于不依赖线程与套接字的确定性测试。
///
/// 每个端点持有一条出站通道和一条入站通道；[`memory_pair`] 返回的两端互连。
/// 通道无界，`send` 不会阻塞；对端被丢弃后，`send` 与 `recv` 都返回
/// [`NetError::Disconnected`]。
pub struct MemoryTransport {
    outbox: Sender<Message>,
    inbox: Receiver<Message>,
}

/// 构造一对互连的内存传输端点。
#[must_use]
pub fn memory_pair() -> (MemoryTransport, MemoryTransport) {
    let (left_tx, left_rx) = mpsc::channel();
    let (right_tx, right_rx) = mpsc::channel();
    (
        MemoryTransport {
            outbox: right_tx,
            inbox: left_rx,
        },
        MemoryTransport {
            outbox: left_tx,
            inbox: right_rx,
        },
    )
}

impl Transport for MemoryTransport {
    fn send(&mut self, message: &Message) -> Result<(), NetError> {
        self.outbox
            .send(message.clone())
            .map_err(|_| NetError::Disconnected)
    }

    fn recv(&mut self) -> Result<Message, NetError> {
        self.inbox.recv().map_err(|_| NetError::Disconnected)
    }
}

/// 监听本机端口，等待客户端接入。
pub struct HostListener {
    listener: TcpListener,
}

impl HostListener {
    /// 绑定地址，例如 `"0.0.0.0:9527"`；端口 `0` 表示由系统分配。
    pub fn bind(addr: impl ToSocketAddrs) -> Result<Self, NetError> {
        Ok(Self {
            listener: TcpListener::bind(addr)?,
        })
    }

    /// 返回实际监听的地址，便于打印给客户端。
    pub fn local_addr(&self) -> Result<SocketAddr, NetError> {
        Ok(self.listener.local_addr()?)
    }

    /// 阻塞等待一个客户端接入。
    pub fn accept(&self) -> Result<Connection, NetError> {
        let (stream, _) = self.listener.accept()?;
        Connection::from_stream(stream)
    }

    /// 设置监听器的阻塞模式；非阻塞模式下用 [`HostListener::try_accept`] 轮询。
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), NetError> {
        self.listener.set_nonblocking(nonblocking)?;
        Ok(())
    }

    /// 非阻塞地尝试接入一个客户端；没有新连接时返回 `Ok(None)`。
    pub fn try_accept(&self) -> Result<Option<Connection>, NetError> {
        match self.listener.accept() {
            Ok((stream, _)) => Ok(Some(Connection::from_stream(stream)?)),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(NetError::Io(err)),
        }
    }
}

/// 作为客户端连接房主。
pub fn connect(addr: impl ToSocketAddrs) -> Result<Connection, NetError> {
    Connection::from_stream(TcpStream::connect(addr)?)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::PROTOCOL_VERSION;
    use crate::handshake::{accept_client, join_game};
    use crate::types::{GameStatus, Side};

    const START_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w";
    const AFTER_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/1P1P1P1P1/1C5C1/9/RNBAKABNR b";
    const WAIT: Duration = Duration::from_secs(2);

    #[test]
    fn recv_rejects_bad_line_then_stops() {
        // 回环上让对端先写一行坏 JSON，再写一行合法消息。
        let listener = HostListener::bind("127.0.0.1:0").expect("可监听");
        let addr = listener.local_addr().expect("可读地址");

        let bad_line = "this is not json\n";
        let good_line = Message::Error {
            message: "后续消息".to_owned(),
        }
        .encode()
        .expect("可编码");

        let handle = thread::spawn(move || {
            let mut conn = listener.accept().expect("可接入");
            conn.writer
                .write_all(bad_line.as_bytes())
                .expect("可写坏行");
            conn.writer
                .write_all(good_line.as_bytes())
                .expect("可写合法行");
            conn.writer.flush().expect("可刷新");
        });

        let mut conn = connect(addr).expect("可连接");
        let err = conn.recv().expect_err("坏 JSON 应报错");
        assert!(matches!(err, NetError::Json(_)), "实际为 {err:?}");
        handle.join().expect("写端线程正常结束");
    }

    #[test]
    fn recv_rejects_oversized_line() {
        // 对端写入不带换行的超长数据，读取端必须报错而不是无限缓冲。
        let listener = HostListener::bind("127.0.0.1:0").expect("可监听");
        let addr = listener.local_addr().expect("可读地址");

        let handle = thread::spawn(move || {
            let mut conn = listener.accept().expect("可接入");
            let payload = vec![b'a'; MAX_MESSAGE_BYTES + 10];
            conn.writer.write_all(&payload).expect("可写超长数据");
            conn.writer.flush().expect("可刷新");
            // 保持连接存活，避免客户端因对端关闭先读到断开错误。
            thread::sleep(Duration::from_millis(200));
        });

        let mut conn = connect(addr).expect("可连接");
        let err = conn.recv().expect_err("超长行应报错");
        let limit = match err {
            NetError::MessageTooLarge { limit } => limit,
            other => panic!("期望 MessageTooLarge，实际为 {other:?}"),
        };
        assert_eq!(limit, MAX_MESSAGE_BYTES);
        handle.join().expect("写端线程正常结束");
    }

    #[test]
    fn recv_reports_timeout_when_peer_is_silent() {
        // 对端保持连接但不发送数据：读超时后应返回 Timeout 而不是无限阻塞。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("可监听");
        let addr = listener.local_addr().expect("可读地址");

        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("可接入");
            thread::sleep(Duration::from_millis(200));
            drop(stream);
        });

        let mut conn = connect(addr).expect("可连接");
        conn.set_read_timeout(Some(Duration::from_millis(50)))
            .expect("可设置读超时");
        let err = conn.recv().expect_err("静默应报超时");
        assert!(matches!(err, NetError::Timeout), "实际为 {err:?}");
        handle.join().expect("服务端线程正常结束");
    }

    #[test]
    fn memory_pair_handshake_succeeds_across_threads() {
        let (mut host, mut client) = memory_pair();
        let (host_tx, host_rx) = mpsc::channel();
        let (client_tx, client_rx) = mpsc::channel();

        let host_thread = thread::spawn(move || {
            let _ = host_tx.send(accept_client(&mut host, START_FEN, Some("房主".to_owned())));
        });
        let client_thread = thread::spawn(move || {
            let _ = client_tx.send(join_game(&mut client, Some("红方玩家".to_owned())));
        });

        let host_info = host_rx
            .recv_timeout(WAIT)
            .expect("房主握手应在时限内返回")
            .expect("房主握手成功");
        let join = client_rx
            .recv_timeout(WAIT)
            .expect("客户端握手应在时限内返回")
            .expect("客户端握手成功");

        assert_eq!(PROTOCOL_VERSION, 8, "协议版本应已升级");
        assert_eq!(join.color, Side::Black, "客户端应执黑");
        assert_eq!(join.fen, START_FEN);
        assert_eq!(join.host_name.as_deref(), Some("房主"));
        assert_eq!(host_info.name.as_deref(), Some("红方玩家"));

        host_thread.join().expect("房主线程正常结束");
        client_thread.join().expect("客户端线程正常结束");
    }

    #[test]
    fn memory_pair_exchanges_move_messages() {
        let (mut host, mut client) = memory_pair();

        client
            .send(&Message::MoveRequest {
                mv: "a3a4".to_owned(),
            })
            .expect("可发送走子请求");
        assert_eq!(
            host.recv().expect("可接收走子请求"),
            Message::MoveRequest {
                mv: "a3a4".to_owned(),
            }
        );

        host.send(&Message::MoveAccepted {
            mv: "a3a4".to_owned(),
            fen: AFTER_FEN.to_owned(),
            status: GameStatus::Check,
        })
        .expect("可发送确认");
        assert_eq!(
            client.recv().expect("可接收确认"),
            Message::MoveAccepted {
                mv: "a3a4".to_owned(),
                fen: AFTER_FEN.to_owned(),
                status: GameStatus::Check,
            }
        );
    }

    #[test]
    fn memory_pair_reports_version_mismatch() {
        let (mut host, mut client) = memory_pair();
        let (result_tx, result_rx) = mpsc::channel();
        let host_thread = thread::spawn(move || {
            let _ = result_tx.send(accept_client(&mut host, START_FEN, None));
        });

        client
            .send(&Message::ClientHello {
                version: 99,
                name: None,
            })
            .expect("可发送 client_hello");

        let Message::Error { message } = client.recv().expect("应收到错误消息") else {
            panic!("版本不符时应回 error");
        };
        assert!(!message.is_empty());

        let err = result_rx
            .recv_timeout(WAIT)
            .expect("房主握手应在时限内返回")
            .expect_err("版本不符应失败");
        assert!(
            matches!(
                err,
                NetError::VersionMismatch { local, remote }
                    if local == PROTOCOL_VERSION && remote == 99
            ),
            "实际为 {err:?}"
        );

        host_thread.join().expect("房主线程正常结束");
    }

    #[test]
    fn memory_pair_reports_old_version_mismatch() {
        // 覆盖 v5 与 v6 两个旧版本。
        for version in [PROTOCOL_VERSION - 2, PROTOCOL_VERSION - 1] {
            let (mut host, mut client) = memory_pair();
            let (result_tx, result_rx) = mpsc::channel();
            let host_thread = thread::spawn(move || {
                let _ = result_tx.send(accept_client(&mut host, START_FEN, None));
            });

            client
                .send(&Message::ClientHello {
                    version,
                    name: None,
                })
                .expect("可发送旧版 client_hello");

            let Message::Error { message } = client.recv().expect("应收到错误消息") else {
                panic!("旧版本不符时应回 error");
            };
            assert!(!message.is_empty());

            let err = result_rx
                .recv_timeout(WAIT)
                .expect("房主握手应在时限内返回")
                .expect_err("旧版本应失败");
            assert!(
                matches!(
                    err,
                    NetError::VersionMismatch { local, remote }
                        if local == PROTOCOL_VERSION && remote == version
                ),
                "实际为 {err:?}"
            );

            host_thread.join().expect("房主线程正常结束");
        }
    }

    #[test]
    fn memory_pair_rejects_v7_handshake() {
        // v7 是升级到 v8 之前的最后一个版本，必须显式拒绝。
        let (mut host, mut client) = memory_pair();
        let (result_tx, result_rx) = mpsc::channel();
        let host_thread = thread::spawn(move || {
            let _ = result_tx.send(accept_client(&mut host, START_FEN, None));
        });

        client
            .send(&Message::ClientHello {
                version: 7,
                name: None,
            })
            .expect("可发送 v7 client_hello");

        let Message::Error { message } = client.recv().expect("应收到错误消息") else {
            panic!("v7 版本不符时应回 error");
        };
        assert!(!message.is_empty());

        let err = result_rx
            .recv_timeout(WAIT)
            .expect("房主握手应在时限内返回")
            .expect_err("v7 握手应失败");
        assert!(
            matches!(
                err,
                NetError::VersionMismatch { local, remote }
                    if local == PROTOCOL_VERSION && remote == 7
            ),
            "实际为 {err:?}"
        );

        host_thread.join().expect("房主线程正常结束");
    }

    #[test]
    fn memory_transport_reports_disconnect_when_peer_dropped() {
        let (mut host, client) = memory_pair();
        drop(client);

        assert!(
            matches!(host.recv(), Err(NetError::Disconnected)),
            "对端关闭后 recv 应返回断开"
        );
        assert!(
            matches!(host.send(&Message::Ping), Err(NetError::Disconnected)),
            "对端关闭后 send 应返回断开"
        );
    }
}
