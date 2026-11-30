//! 握手流程：客户端先发言，房主校验版本后分配阵营与初始局面。

use crate::PROTOCOL_VERSION;
use crate::error::NetError;
use crate::message::Message;
use crate::transport::Transport;
use crate::types::Side;

/// 房主在握手中了解到的客户端信息。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerInfo {
    /// 客户端昵称。
    pub name: Option<String>,
}

/// 客户端握手后拿到的开局信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinInfo {
    /// 当前局面 FEN。
    pub fen: String,
    /// 开局局面 FEN，供重连时恢复棋谱。
    pub initial_fen: String,
    /// 已走完的着法（坐标记谱），供重连时恢复棋谱。
    pub moves: Vec<String>,
    /// 房主分配给客户端的阵营。
    pub color: Side,
    /// 房主昵称。
    pub host_name: Option<String>,
}

/// 房主侧握手：读取 `ClientHello`，校验版本，回 `ServerHello`。
///
/// 仅用于首次握手，等同于「初始局面即当前局面、棋谱为空」的
/// [`accept_client_with_state`]。
pub fn accept_client<T: Transport>(
    conn: &mut T,
    fen: &str,
    name: Option<String>,
) -> Result<PeerInfo, NetError> {
    accept_client_with_state(conn, fen, fen, &[], name)
}

/// 房主侧握手，并下发完整的对局状态。
///
/// `fen` 为当前局面，`initial_fen` 与 `moves` 供对端（重连时）重建棋谱。
/// 版本不符时先回一条 `Error`，再返回 [`NetError::VersionMismatch`]。
pub fn accept_client_with_state<T: Transport>(
    conn: &mut T,
    fen: &str,
    initial_fen: &str,
    moves: &[String],
    name: Option<String>,
) -> Result<PeerInfo, NetError> {
    let peer_name = match conn.recv()? {
        Message::ClientHello {
            version,
            name: peer_name,
        } => {
            if version != PROTOCOL_VERSION {
                conn.send(&Message::Error {
                    message: format!("协议版本不匹配：房主 {PROTOCOL_VERSION}，客户端 {version}"),
                })?;
                return Err(NetError::VersionMismatch {
                    local: PROTOCOL_VERSION,
                    remote: version,
                });
            }
            peer_name
        }
        other => {
            return Err(NetError::Protocol(format!(
                "握手首个消息必须是 client_hello，实际收到 {other:?}"
            )));
        }
    };

    conn.send(&Message::ServerHello {
        version: PROTOCOL_VERSION,
        color: Side::Black,
        fen: fen.to_owned(),
        name,
        initial_fen: initial_fen.to_owned(),
        moves: moves.to_vec(),
    })?;

    Ok(PeerInfo { name: peer_name })
}

/// 客户端侧握手：发送 `ClientHello`，读取并校验 `ServerHello`。
pub fn join_game<T: Transport>(conn: &mut T, name: Option<String>) -> Result<JoinInfo, NetError> {
    conn.send(&Message::ClientHello {
        version: PROTOCOL_VERSION,
        name,
    })?;

    match conn.recv()? {
        Message::ServerHello {
            version,
            color,
            fen,
            name: host_name,
            initial_fen,
            moves,
        } => {
            if version != PROTOCOL_VERSION {
                return Err(NetError::VersionMismatch {
                    local: PROTOCOL_VERSION,
                    remote: version,
                });
            }
            Ok(JoinInfo {
                fen,
                initial_fen,
                moves,
                color,
                host_name,
            })
        }
        Message::Error { message } => Err(NetError::Protocol(message)),
        other => Err(NetError::Protocol(format!(
            "握手期望 server_hello，实际收到 {other:?}"
        ))),
    }
}
