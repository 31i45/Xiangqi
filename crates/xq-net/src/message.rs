//! 协议消息定义与按行 JSON 编解码。

use serde::{Deserialize, Serialize};

use crate::error::NetError;
use crate::types::{GameStatus, Side};

/// 一条协议消息，序列化后以 `\n` 结尾独占一行。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    /// 客户端问候，握手的第一步。
    ClientHello {
        /// 客户端协议版本。
        version: u16,
        /// 客户端昵称。
        name: Option<String>,
    },
    /// 房主问候，握手成功的应答。
    ServerHello {
        /// 房主协议版本。
        version: u16,
        /// 分配给客户端（房主自己固定为红方）的阵营。
        color: Side,
        /// 当前局面 FEN。
        fen: String,
        /// 房主昵称。
        name: Option<String>,
        /// 开局局面 FEN；断线重连时与 `moves` 一起恢复整局棋谱。
        #[serde(default)]
        initial_fen: String,
        /// 已走完的着法（坐标记谱），用于断线重连后恢复棋谱。
        #[serde(default)]
        moves: Vec<String>,
    },
    /// 客户端请求走子。
    MoveRequest {
        /// 坐标记谱，如 `a3a4`。
        mv: String,
    },
    /// 房主接受走子并下发新局面。
    MoveAccepted {
        /// 被接受的坐标记谱。
        mv: String,
        /// 走子后的局面 FEN。
        fen: String,
        /// 走子后的对局状态。
        status: GameStatus,
    },
    /// 房主拒绝走子。
    MoveRejected {
        /// 被拒绝的坐标记谱。
        mv: String,
        /// 拒绝原因。
        reason: String,
    },
    /// 通用错误，握手版本不符时也用它回报。
    Error {
        /// 错误描述。
        message: String,
    },
    /// 请求悔棋一手；仅客户端发送，房主决定是否同意。
    UndoRequest,
    /// 房主同意悔棋并下发悔棋后的局面。
    UndoAccepted {
        /// 悔棋后的局面 FEN。
        fen: String,
        /// 悔棋后的对局状态。
        status: GameStatus,
    },
    /// 房主拒绝悔棋请求。
    UndoRejected {
        /// 拒绝原因。
        reason: String,
    },
    /// 请求重开一局；仅客户端发送，房主决定是否同意。
    RestartRequest,
    /// 房主同意重开并下发开局局面。
    RestartAccepted {
        /// 重开后的局面 FEN。
        fen: String,
        /// 重开后的对局状态。
        status: GameStatus,
    },
    /// 房主拒绝重开请求。
    RestartRejected {
        /// 拒绝原因。
        reason: String,
    },
    /// 客户端身份证明（握手前置）：签名覆盖 `xq-auth-v1|client|<nonce>`。
    AuthRequest {
        /// 客户端生成的一次性随机数。
        nonce: String,
        /// 客户端设备标识。
        device_id: String,
        /// 客户端设备公钥（十六进制）。
        public_key_hex: String,
        /// 对约定消息的签名（十六进制）。
        signature_hex: String,
    },
    /// 房主身份证明：签名覆盖 `xq-auth-v1|host|<nonce>`，并回显客户端随机数。
    AuthResponse {
        /// 回显的客户端随机数。
        nonce: String,
        /// 房主设备标识。
        device_id: String,
        /// 房主设备公钥（十六进制）。
        public_key_hex: String,
        /// 对约定消息的签名（十六进制）。
        signature_hex: String,
    },
    /// 身份校验失败。
    AuthRejected {
        /// 拒绝原因。
        reason: String,
    },
    /// 主动离开当前对局：对局结束，但连接本身仍可继续使用。
    Leave,
    /// 关闭连接：本端即将断开，接收方应停止收发并释放连接资源。
    ///
    /// 与 [`Message::Leave`] 的区别：`Leave` 只结束对局，`Close` 关闭连接。
    Close,
    /// 心跳请求，接收方应尽快回 [`Message::Pong`]。
    Ping,
    /// 心跳应答。
    Pong,
}

impl Message {
    /// 编码为单行 JSON，末尾带 `\n`。
    pub fn encode(&self) -> Result<String, NetError> {
        let mut line = serde_json::to_string(self)?;
        line.push('\n');
        Ok(line)
    }

    /// 解码一行 JSON，自动去除首尾空白。
    ///
    /// 空行、非法 JSON、未知字段与未知消息类型都会返回错误，不会 panic。
    pub fn decode(line: &str) -> Result<Self, NetError> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err(NetError::Protocol("空行不是合法消息".to_owned()));
        }
        Ok(serde_json::from_str(trimmed)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_messages() -> Vec<Message> {
        vec![
            Message::ClientHello {
                version: crate::PROTOCOL_VERSION,
                name: Some("红方玩家".to_owned()),
            },
            Message::ServerHello {
                version: crate::PROTOCOL_VERSION,
                color: Side::Black,
                fen: "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w".to_owned(),
                name: None,
                initial_fen: "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w"
                    .to_owned(),
                moves: vec!["a3a4".to_owned()],
            },
            Message::MoveRequest {
                mv: "a3a4".to_owned(),
            },
            Message::MoveAccepted {
                mv: "a3a4".to_owned(),
                fen: "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/1P1P1P1P1/1C5C1/9/RNBAKABNR b".to_owned(),
                status: GameStatus::Check,
            },
            Message::MoveAccepted {
                mv: "b2b3".to_owned(),
                fen: "fen".to_owned(),
                status: GameStatus::Draw {
                    reason: crate::DrawReason::InsufficientMaterial,
                },
            },
            Message::MoveAccepted {
                mv: "b2b3".to_owned(),
                fen: "fen".to_owned(),
                status: GameStatus::Draw {
                    reason: crate::DrawReason::ThreefoldRepetition,
                },
            },
            Message::MoveAccepted {
                mv: "b2b3".to_owned(),
                fen: "fen".to_owned(),
                status: GameStatus::Forfeit {
                    winner: Side::Black,
                    reason: crate::ForfeitReason::PerpetualCheck,
                },
            },
            Message::MoveRejected {
                mv: "a3a4".to_owned(),
                reason: "该走法不合法".to_owned(),
            },
            Message::Error {
                message: "协议版本不匹配".to_owned(),
            },
            Message::UndoRequest,
            Message::UndoAccepted {
                fen: "fen".to_owned(),
                status: GameStatus::Ongoing,
            },
            Message::UndoRejected {
                reason: "对手不同意悔棋".to_owned(),
            },
            Message::RestartRequest,
            Message::RestartAccepted {
                fen: "fen".to_owned(),
                status: GameStatus::Ongoing,
            },
            Message::RestartRejected {
                reason: "对手不同意重开".to_owned(),
            },
            Message::AuthRequest {
                nonce: "nonce".to_owned(),
                device_id: "device".to_owned(),
                public_key_hex: "pk".to_owned(),
                signature_hex: "sig".to_owned(),
            },
            Message::AuthResponse {
                nonce: "nonce".to_owned(),
                device_id: "device".to_owned(),
                public_key_hex: "pk".to_owned(),
                signature_hex: "sig".to_owned(),
            },
            Message::AuthRejected {
                reason: "签名无效".to_owned(),
            },
            Message::Leave,
            Message::Close,
            Message::Ping,
            Message::Pong,
        ]
    }

    #[test]
    fn rounds_trip_every_message() {
        for message in all_messages() {
            let line = message.encode().expect("可编码");
            assert!(line.ends_with('\n'), "编码结果必须以换行结尾");
            assert_eq!(Message::decode(&line).expect("可解码"), message);
        }
    }

    #[test]
    fn encode_shape_is_stable() {
        let line = Message::ClientHello {
            version: 1,
            name: None,
        }
        .encode()
        .expect("可编码");
        assert_eq!(
            line,
            "{\"type\":\"client_hello\",\"version\":1,\"name\":null}\n"
        );

        let line = Message::MoveAccepted {
            mv: "a3a4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Checkmate { winner: Side::Red },
        }
        .encode()
        .expect("可编码");
        assert_eq!(
            line,
            "{\"type\":\"move_accepted\",\"mv\":\"a3a4\",\"fen\":\"fen\",\
             \"status\":{\"state\":\"checkmate\",\"winner\":\"red\"}}\n"
        );

        let line = Message::MoveAccepted {
            mv: "b2b3".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Draw {
                reason: crate::DrawReason::SixtyMoveRule,
            },
        }
        .encode()
        .expect("可编码");
        assert_eq!(
            line,
            "{\"type\":\"move_accepted\",\"mv\":\"b2b3\",\"fen\":\"fen\",\
             \"status\":{\"state\":\"draw\",\"reason\":\"sixty_move_rule\"}}\n"
        );

        let line = Message::MoveAccepted {
            mv: "b2b3".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Red,
                reason: crate::ForfeitReason::PerpetualCheck,
            },
        }
        .encode()
        .expect("可编码");
        assert_eq!(
            line,
            "{\"type\":\"move_accepted\",\"mv\":\"b2b3\",\"fen\":\"fen\",\
             \"status\":{\"state\":\"forfeit\",\"winner\":\"red\",\
             \"reason\":\"perpetual_check\"}}\n"
        );
    }

    #[test]
    fn lifecycle_messages_encode_as_single_line() {
        for (message, expected) in [
            (Message::Leave, "{\"type\":\"leave\"}\n"),
            (Message::Close, "{\"type\":\"close\"}\n"),
            (Message::Ping, "{\"type\":\"ping\"}\n"),
            (Message::Pong, "{\"type\":\"pong\"}\n"),
        ] {
            let line = message.encode().expect("可编码");
            assert_eq!(line, expected, "生命周期消息编码形状必须稳定");
            assert_eq!(line.matches('\n').count(), 1, "必须恰好一行");
            assert_eq!(Message::decode(&line).expect("可解码"), message);
            assert_eq!(Message::decode(line.trim_end()).expect("可解码"), message);
        }
    }

    #[test]
    fn rejects_malformed_lines() {
        for bad in [
            "",
            "   ",
            "\n",
            "not json",
            "{\"type\":\"client_hello\"}",
            "{\"type\":\"bogus\"}",
            "{\"version\":1}",
            "[]",
            "{\"type\":\"client_hello\",\"version\":1,\"name\":null,\"extra\":1}",
            "{\"type\":\"move_request\",\"mv\":\"a3a4\",\"extra\":1}",
        ] {
            assert!(Message::decode(bad).is_err(), "应拒绝：{bad:?}");
        }
    }

    #[test]
    fn decode_tolerates_surrounding_whitespace() {
        let message = Message::Error {
            message: "测试".to_owned(),
        };
        let padded = format!("\r\n  {}\t ", message.encode().expect("可编码"));
        assert_eq!(Message::decode(&padded).expect("可解码"), message);
    }
}
