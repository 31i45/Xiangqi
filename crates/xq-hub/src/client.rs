//! 客户端快速匹配：连接 hub、排队，并按分配到的角色建立直连对局。

use std::io::{self, BufReader, Read};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use xq_net::{Connection, HostListener};

use crate::protocol::{HubMessage, HubRole, read_message, write_message};

/// 默认的匹配超时。
pub const DEFAULT_MATCH_TIMEOUT: Duration = Duration::from_secs(30);
/// 建立 TCP 连接的最长等待时间；避免 hub 地址不可达时长时间挂起。
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// 匹配为房主后的结果。
pub struct MatchedHost {
    /// 房间标识。
    pub room: String,
    /// 已绑定端口的监听器，调用方应随后 `accept()` 并完成 `xq-net` 握手。
    pub listener: HostListener,
}

/// 匹配为客户端后的结果。
pub struct MatchedClient {
    /// 房间标识。
    pub room: String,
    /// 已直连房主的连接，调用方应随后完成 `xq-net` 握手。
    pub conn: Connection,
}

/// 快速匹配的结果。
pub enum Match {
    /// 本端是房主（红方）。
    Host(MatchedHost),
    /// 本端是客户端（黑方）。
    Client(MatchedClient),
}

/// 中继匹配得到的一条已配对连接。
pub struct RelayPeer {
    /// 房间标识。
    pub room: String,
    /// 与本端对局的连接；hub 会在后台双向转发字节。
    pub conn: Connection,
}

/// 中继匹配的结果。
pub enum RelayMatch {
    /// 本端是房主（红方）。
    Host(RelayPeer),
    /// 本端是客户端（黑方）。
    Client(RelayPeer),
}

/// 以默认超时连接 hub 并完成快速匹配。
pub fn quick_match(hub_addr: &str, name: Option<String>) -> io::Result<Match> {
    quick_match_with_timeout(hub_addr, name, DEFAULT_MATCH_TIMEOUT)
}

/// 连接 hub 并完成快速匹配，`timeout` 用作 hub 连接上的单次读超时。
///
/// 房主会在上报监听端口后立即返回，客户端则由 hub 收到端口后告知地址，
/// 因此客户端拿到的地址对应的监听器一定已经就绪。
pub fn quick_match_with_timeout(
    hub_addr: &str,
    name: Option<String>,
    timeout: Duration,
) -> io::Result<Match> {
    let stream = connect_with_timeout(hub_addr, timeout.min(DEFAULT_CONNECT_TIMEOUT))?;
    stream.set_read_timeout(Some(timeout))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    write_message(&mut writer, &HubMessage::Queue { name, relay: false })?;

    let (room, role) = match read_message(&mut reader)? {
        HubMessage::Assigned { room, role } => (room, role),
        HubMessage::Error { message } => return Err(io::Error::other(message)),
        other => {
            return Err(protocol_error(format!(
                "匹配期望 assigned，实际收到 {other:?}"
            )));
        }
    };

    match role {
        HubRole::Host => {
            let listener = HostListener::bind(("0.0.0.0", 0)).map_err(io::Error::other)?;
            let port = listener.local_addr().map_err(io::Error::other)?.port();
            write_message(
                &mut writer,
                &HubMessage::HostReady {
                    room: room.clone(),
                    port,
                },
            )?;
            // 端口上报后立即返回，hub 收到 HostReady 才会把地址告诉客户端。
            Ok(Match::Host(MatchedHost { room, listener }))
        }
        HubRole::Client => {
            let peer = match read_message(&mut reader)? {
                HubMessage::Paired {
                    room: paired_room,
                    role: HubRole::Client,
                    peer,
                } => {
                    if paired_room != room {
                        return Err(protocol_error(format!(
                            "房间不一致：分配为 {room}，配对为 {paired_room}"
                        )));
                    }
                    peer
                }
                HubMessage::Error { message } => return Err(io::Error::other(message)),
                other => {
                    return Err(protocol_error(format!(
                        "匹配期望 paired，实际收到 {other:?}"
                    )));
                }
            };
            let conn = xq_net::connect(peer.as_str()).map_err(io::Error::other)?;
            Ok(Match::Client(MatchedClient { room, conn }))
        }
    }
}

fn protocol_error(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// 以默认超时连接 hub 并申请中继匹配。
pub fn quick_match_relay(hub_addr: &str, name: Option<String>) -> io::Result<RelayMatch> {
    quick_match_relay_with_timeout(hub_addr, name, DEFAULT_MATCH_TIMEOUT)
}

/// 连接 hub 并申请中继匹配：配对后由 hub 双向转发字节，双方在同一连接上对局。
///
/// 与直连模式不同，房主不需要公网可达的监听端口，适合公网快速匹配。
pub fn quick_match_relay_with_timeout(
    hub_addr: &str,
    name: Option<String>,
    timeout: Duration,
) -> io::Result<RelayMatch> {
    let mut stream = connect_with_timeout(hub_addr, timeout.min(DEFAULT_CONNECT_TIMEOUT))?;
    stream.set_read_timeout(Some(timeout))?;
    let mut writer = stream.try_clone()?;

    write_message(&mut writer, &HubMessage::Queue { name, relay: true })?;

    // 逐字节读取，避免 BufReader 预读走后续的对局字节。
    let (room, role) = match read_message_exact(&mut stream)? {
        HubMessage::Assigned { room, role } => (room, role),
        HubMessage::Error { message } => return Err(io::Error::other(message)),
        other => {
            return Err(protocol_error(format!(
                "匹配期望 assigned，实际收到 {other:?}"
            )));
        }
    };

    match read_message_exact(&mut stream)? {
        HubMessage::Paired {
            room: paired_room,
            role: paired_role,
            ..
        } => {
            if paired_room != room || paired_role != role {
                return Err(protocol_error(format!(
                    "配对结果不一致：分配为 {room}/{role:?}，配对为 {paired_room}/{paired_role:?}"
                )));
            }
        }
        HubMessage::Error { message } => return Err(io::Error::other(message)),
        other => {
            return Err(protocol_error(format!(
                "匹配期望 paired，实际收到 {other:?}"
            )));
        }
    }

    drop(writer);
    let conn = Connection::from_tcp(stream).map_err(io::Error::other)?;
    Ok(match role {
        HubRole::Host => RelayMatch::Host(RelayPeer { room, conn }),
        HubRole::Client => RelayMatch::Client(RelayPeer { room, conn }),
    })
}

/// 逐字节读取一行 hub 消息，不预读对局字节。
fn read_message_exact(stream: &mut TcpStream) -> io::Result<HubMessage> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "hub 连接已关闭",
                ));
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
                if line.len() > 64 * 1024 {
                    return Err(protocol_error("hub 消息过长".to_owned()));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    let line = String::from_utf8(line).map_err(|err| protocol_error(err.to_string()))?;
    HubMessage::decode(&line).map_err(|err| protocol_error(err.to_string()))
}

/// 在给定超时内连接 hub；地址可解析为多个候选时依次尝试。
fn connect_with_timeout(hub_addr: &str, timeout: Duration) -> io::Result<TcpStream> {
    let mut last_error = None;
    for addr in hub_addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("匹配服务地址无法解析")))
}
