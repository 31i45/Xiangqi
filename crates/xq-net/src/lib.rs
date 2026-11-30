//! 局域网直连网络层：按行 JSON 协议与阻塞式 TCP 传输。
//!
//! 本 crate 不依赖规则引擎，局面与走法一律用字符串（FEN / 坐标记谱）表示。

mod error;
mod handshake;
mod message;
mod transport;
mod types;

pub use error::NetError;
pub use handshake::{JoinInfo, PeerInfo, accept_client, accept_client_with_state, join_game};
pub use message::Message;
pub use transport::{
    Connection, HostListener, MAX_MESSAGE_BYTES, MemoryTransport, Transport, connect, memory_pair,
};
pub use types::{DrawReason, ForfeitReason, GameStatus, Side};

/// 当前协议版本。握手时双方必须一致。
///
/// 版本 2 新增 `leave` / `close` / `ping` / `pong` 生命周期消息；
/// 版本 3 新增联机悔棋与重开的请求/确认消息；
/// 版本 4 让 `server_hello` 携带开局局面与棋谱，支持断线重连恢复；
/// 版本 5 新增握手前置的身份签名消息；
/// 版本 6 新增和棋状态；
/// 版本 7 新增重复/长将裁决；
/// 版本 8 让判负/和棋原因与本地规则一一对应，移除有损映射。
///
/// # 兼容性
///
/// v8 为 **BREAKING** 变更：`ForfeitReason` / `DrawReason` 枚举扩展为与本地
/// 规则一一对应。v7 及更旧客户端与 v8 对端握手会因版本不一致被直接拒绝，
/// 不做静默降级；升级时双方必须同时更新到 v8。
pub const PROTOCOL_VERSION: u16 = 8;
