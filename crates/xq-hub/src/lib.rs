//! 最小匹配服务：排队、配对与房间建立。
//!
//! `xq-hub` 复用 `xq-net` 的「房主权威」模型，但只负责撮合：
//! hub 按到达顺序把两名排队者配成一对，先到者为房主（红方）、后到者为客户端（黑方）。
//! 支持两种模式：
//! - 直连：[`quick_match`] 交换房主监听地址后关闭连接，之后由房主校验全部走子；
//! - 中继：[`quick_match_relay`] 配对后由 hub 双向转发原始字节，双方在同一条
//!   hub 连接上完成 `xq-net` 握手与对局，房主无需公网可达。
//!
//! 直连对局流程：
//! 1. 双方调用 [`quick_match`] 连接 hub 并发送 `queue`；
//! 2. hub 分配角色，房主自行 `HostListener::bind(("0.0.0.0", 0))` 后上报 `host_ready`；
//! 3. hub 用「房主连接的远端 IP + 上报端口」拼出地址，通过 `paired` 发给客户端；
//! 4. 客户端 `xq_net::connect` 直连房主，双方沿用 `accept_client` / `join_game` 握手。
//!
//! # 已知限制
//! hub 只在内存中撮合，不含断线重连凭证，也不持久化房间；
//! 身份签名校验由上层（`xq-play`）在握手前完成，hub 不感知设备身份。

mod client;
mod protocol;
mod server;

pub use client::{
    DEFAULT_MATCH_TIMEOUT, Match, MatchedClient, MatchedHost, RelayMatch, RelayPeer, quick_match,
    quick_match_relay, quick_match_relay_with_timeout, quick_match_with_timeout,
};
pub use protocol::{HubMessage, HubRole};
pub use server::{
    DEFAULT_HOST_READY_TIMEOUT, DEFAULT_QUEUE_TIMEOUT, HubConfig, HubHandle, HubServer,
};
