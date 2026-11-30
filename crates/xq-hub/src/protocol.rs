//! 匹配服务协议：按行 JSON 消息。
//!
//! 与 `xq-net` 的棋局消息相互独立：hub 只负责排队、配对与交换地址，
//! 不接触 FEN 或走法，因此另用一套简短协议。

use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};

/// 配对房间中的角色。
///
/// 先进入队列的一方为房主（红方），后进入的一方为客户端（黑方）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HubRole {
    /// 房主：自行监听端口并把端口报给 hub，等待客户端直连。
    Host,
    /// 客户端：收到 hub 下发的房主地址后主动直连。
    Client,
}

/// 匹配服务协议消息，序列化后以 `\n` 结尾独占一行。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HubMessage {
    /// 客户端请求进入匹配队列。
    Queue {
        /// 可选昵称，仅用于展示，不参与配对。
        name: Option<String>,
        /// 是否要求 hub 在配对后中继字节；`false` 表示双方直连。
        #[serde(default, skip_serializing_if = "is_false")]
        relay: bool,
    },
    /// hub 告知客户端已被选中并分配角色。
    Assigned {
        /// 房间标识，双方一致。
        room: String,
        /// 本端角色。
        role: HubRole,
    },
    /// 房主上报自己的监听端口。
    HostReady {
        /// 房间标识，必须与 `assigned` 中的一致。
        room: String,
        /// 房主实际监听的端口。
        port: u16,
    },
    /// hub 告知双方可以直连对局。
    Paired {
        /// 房间标识，双方一致。
        room: String,
        /// 本端角色。
        role: HubRole,
        /// 对端地址：客户端拿到 `房主IP:端口`，房主拿到客户端 IP（可能为空）。
        peer: String,
    },
    /// 通用错误，出现后 hub 会关闭该连接。
    Error {
        /// 错误描述。
        message: String,
    },
}

impl HubMessage {
    /// 编码为单行 JSON，末尾带 `\n`。
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        let mut line = serde_json::to_string(self)?;
        line.push('\n');
        Ok(line)
    }

    /// 解码一行 JSON，自动去除首尾空白。
    ///
    /// 空行、非法 JSON、未知字段与未知消息类型都会返回错误，不会 panic。
    pub fn decode(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line.trim())
    }
}

/// 判断布尔字段是否为 `false`，用于让缺省字段不参与序列化。
fn is_false(value: &bool) -> bool {
    !*value
}

/// 写入一条消息并立即 flush。
pub(crate) fn write_message(writer: &mut impl Write, message: &HubMessage) -> io::Result<()> {
    let line = message.encode().map_err(io::Error::other)?;
    writer.write_all(line.as_bytes())?;
    writer.flush()
}

/// 读取一条消息；对端正常关闭时返回 [`io::ErrorKind::UnexpectedEof`]。
///
/// 底层套接字设置了读超时，超时会以 [`io::ErrorKind::WouldBlock`] 或
/// [`io::ErrorKind::TimedOut`] 返回，由调用方决定是否终止。
pub(crate) fn read_message(reader: &mut impl BufRead) -> io::Result<HubMessage> {
    let mut line = String::new();
    let read = reader.read_line(&mut line)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "hub 连接已关闭",
        ));
    }
    HubMessage::decode(&line).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_messages() -> Vec<HubMessage> {
        vec![
            HubMessage::Queue {
                name: Some("玩家".to_owned()),
                relay: false,
            },
            HubMessage::Queue {
                name: None,
                relay: true,
            },
            HubMessage::Assigned {
                room: "room-1".to_owned(),
                role: HubRole::Host,
            },
            HubMessage::HostReady {
                room: "room-1".to_owned(),
                port: 9527,
            },
            HubMessage::Paired {
                room: "room-1".to_owned(),
                role: HubRole::Client,
                peer: "127.0.0.1:9527".to_owned(),
            },
            HubMessage::Error {
                message: "排队超时".to_owned(),
            },
        ]
    }

    #[test]
    fn rounds_trip_every_message() {
        for message in all_messages() {
            let line = message.encode().expect("可编码");
            assert!(line.ends_with('\n'), "编码结果必须以换行结尾");
            assert_eq!(HubMessage::decode(&line).expect("可解码"), message);
        }
    }

    #[test]
    fn encode_shape_is_stable() {
        let line = HubMessage::Queue {
            name: None,
            relay: false,
        }
        .encode()
        .expect("可编码");
        assert_eq!(line, "{\"type\":\"queue\",\"name\":null}\n");
        let line = HubMessage::Queue {
            name: None,
            relay: true,
        }
        .encode()
        .expect("可编码");
        assert_eq!(line, "{\"type\":\"queue\",\"name\":null,\"relay\":true}\n");

        let line = HubMessage::Paired {
            room: "room-2".to_owned(),
            role: HubRole::Client,
            peer: "10.0.0.2:7000".to_owned(),
        }
        .encode()
        .expect("可编码");
        assert_eq!(
            line,
            "{\"type\":\"paired\",\"room\":\"room-2\",\"role\":\"client\",\
             \"peer\":\"10.0.0.2:7000\"}\n"
        );
    }

    #[test]
    fn rejects_malformed_lines() {
        for bad in [
            "",
            "   ",
            "\n",
            "not json",
            "{\"type\":\"bogus\"}",
            "{\"type\":\"queue\",\"name\":null,\"extra\":1}",
            "{\"type\":\"assigned\",\"room\":\"r\"}",
            "{\"type\":\"assigned\",\"room\":\"r\",\"role\":\"spectator\"}",
            "{\"type\":\"host_ready\",\"room\":\"r\",\"port\":70000}",
            "[]",
        ] {
            assert!(HubMessage::decode(bad).is_err(), "应拒绝：{bad:?}");
        }
    }

    #[test]
    fn decode_tolerates_surrounding_whitespace() {
        let message = HubMessage::Error {
            message: "测试".to_owned(),
        };
        let padded = format!("\r\n  {}\t ", message.encode().expect("可编码"));
        assert_eq!(HubMessage::decode(&padded).expect("可解码"), message);
    }
}
