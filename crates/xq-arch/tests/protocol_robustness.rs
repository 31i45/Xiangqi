//! 协议健壮性：解码任意输入不 panic，且所有消息变体可无损往返。

use xq_net::{DrawReason, ForfeitReason, GameStatus, Message, Side};

/// 覆盖 `Message` 全部变体（含 `GameStatus` 全部状态）的样本。
fn all_messages() -> Vec<Message> {
    vec![
        Message::ClientHello {
            version: 1,
            name: None,
        },
        Message::ClientHello {
            version: u16::MAX,
            name: Some("红方 \"玩家\"\n".to_owned()),
        },
        Message::ServerHello {
            version: 1,
            color: Side::Red,
            fen: "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1".to_owned(),
            name: Some("房主".to_owned()),
            initial_fen: "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1"
                .to_owned(),
            moves: vec!["a3a4".to_owned(), "a9a8".to_owned()],
        },
        Message::ServerHello {
            version: 1,
            color: Side::Black,
            fen: String::new(),
            name: None,
            initial_fen: String::new(),
            moves: Vec::new(),
        },
        Message::MoveRequest {
            mv: "a3a4".to_owned(),
        },
        Message::MoveRequest { mv: String::new() },
        Message::MoveAccepted {
            mv: "a3a4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Ongoing,
        },
        Message::MoveAccepted {
            mv: "i9i8".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Check,
        },
        Message::MoveAccepted {
            mv: "e0e1".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Checkmate { winner: Side::Red },
        },
        Message::MoveAccepted {
            mv: "e9e8".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Stalemate {
                winner: Side::Black,
            },
        },
        Message::MoveAccepted {
            mv: "c3c4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Draw {
                reason: DrawReason::InsufficientMaterial,
            },
        },
        Message::MoveAccepted {
            mv: "g3g4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Draw {
                reason: DrawReason::SixtyMoveRule,
            },
        },
        Message::MoveAccepted {
            mv: "h3h4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Draw {
                reason: DrawReason::ThreefoldRepetition,
            },
        },
        Message::MoveAccepted {
            mv: "h9h8".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Red,
                reason: ForfeitReason::PerpetualCheck,
            },
        },
        Message::MoveAccepted {
            mv: "a3a4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Red,
                reason: ForfeitReason::PerpetualMateThreat,
            },
        },
        Message::MoveAccepted {
            mv: "a3a4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Black,
                reason: ForfeitReason::PerpetualChase,
            },
        },
        Message::MoveAccepted {
            mv: "b3b4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Red,
                reason: ForfeitReason::PerpetualCheckAndChase,
            },
        },
        Message::MoveAccepted {
            mv: "b3b4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Black,
                reason: ForfeitReason::PerpetualCheckAndMateThreat,
            },
        },
        Message::MoveAccepted {
            mv: "c3c4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Red,
                reason: ForfeitReason::PerpetualMateThreatAndChase,
            },
        },
        Message::MoveAccepted {
            mv: "d3d4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Black,
                reason: ForfeitReason::Resignation,
            },
        },
        Message::MoveAccepted {
            mv: "e3e4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Forfeit {
                winner: Side::Red,
                reason: ForfeitReason::Timeout,
            },
        },
        Message::MoveAccepted {
            mv: "f3f4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Draw {
                reason: DrawReason::MutualProhibitedMoves,
            },
        },
        Message::MoveAccepted {
            mv: "g3g4".to_owned(),
            fen: "fen".to_owned(),
            status: GameStatus::Draw {
                reason: DrawReason::Agreement,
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
            fen: String::new(),
            status: GameStatus::Check,
        },
        Message::UndoRejected {
            reason: "没有可悔的棋".to_owned(),
        },
        Message::RestartRequest,
        Message::RestartAccepted {
            fen: "fen".to_owned(),
            status: GameStatus::Stalemate {
                winner: Side::Black,
            },
        },
        Message::RestartRejected {
            reason: "对局进行中不允许重开".to_owned(),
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
fn every_message_roundtrips_on_exactly_one_line() {
    for message in all_messages() {
        let encoded = message.encode().expect("编码必须成功");
        assert!(
            encoded.ends_with('\n'),
            "编码结果必须以换行结尾：{encoded:?}"
        );

        let body = &encoded[..encoded.len() - 1];
        assert!(!body.contains('\n'), "编码结果必须恰好一行：{encoded:?}");
        assert!(!body.contains('\r'), "编码结果不应包含回车：{encoded:?}");

        assert_eq!(
            Message::decode(&encoded).expect("编码结果必须可解码"),
            message
        );
        assert_eq!(
            Message::decode(body).expect("去掉行尾换行后必须可解码"),
            message
        );
    }
}

#[test]
fn decode_never_panics_on_random_input() {
    let mut rng = Lcg::new(0x5eed_1234_abcd_9876);
    let characters: Vec<char> = (0x20u8..=0x7e).map(char::from).collect();

    let mut decoded = 0usize;
    let mut rejected = 0usize;
    for _ in 0..5000 {
        let len = rng.below(201);
        let input: String = (0..len)
            .map(|_| characters[rng.below(characters.len())])
            .collect();
        // 只关心返回 Ok/Err：任何输入都不得 panic。
        match Message::decode(&input) {
            Ok(_) => decoded += 1,
            Err(_) => rejected += 1,
        }
    }
    assert_eq!(
        decoded + rejected,
        5000,
        "全部输入都必须走完 Ok 或 Err 分支"
    );
}

/// 确定性线性同余生成器，保证测试可复现。
struct Lcg {
    state: u64,
}

impl Lcg {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.state
    }

    /// 返回 `0..upper` 内的伪随机数；`upper` 必须大于 0。
    fn below(&mut self, upper: usize) -> usize {
        (self.next_u64() >> 11) as usize % upper
    }
}
