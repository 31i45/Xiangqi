//! 本机回环上的端到端测试：握手、走子流程、版本校验与断线处理。

use std::thread;
use std::time::Duration;

use xq_net::{
    GameStatus, HostListener, Message, NetError, PROTOCOL_VERSION, Side, accept_client, connect,
    join_game,
};

const START_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w";
const AFTER_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/1P1P1P1P1/1C5C1/9/RNBAKABNR b";

/// 绑定回环端口并返回监听器与地址。
fn listener() -> (HostListener, std::net::SocketAddr) {
    let listener = HostListener::bind("127.0.0.1:0").expect("可监听回环地址");
    let addr = listener.local_addr().expect("可读取监听地址");
    (listener, addr)
}

#[test]
fn handshake_succeeds_on_loopback() {
    let (listener, addr) = listener();
    let host = thread::spawn(move || {
        let mut conn = listener.accept().expect("可接受连接");
        let info =
            accept_client(&mut conn, START_FEN, Some("房主".to_owned())).expect("房主握手成功");
        assert_eq!(info.name.as_deref(), Some("红方玩家"));
        conn
    });

    let mut conn = connect(addr).expect("可连接房主");
    let join = join_game(&mut conn, Some("红方玩家".to_owned())).expect("客户端握手成功");

    assert_eq!(join.color, Side::Black);
    assert_eq!(join.fen, START_FEN);
    assert_eq!(join.host_name.as_deref(), Some("房主"));
    assert_eq!(conn.peer_addr().expect("可读对端地址"), addr);

    let _host_conn = host.join().expect("房主线程正常结束");
}

#[test]
fn move_exchange_keeps_line_order() {
    let (listener, addr) = listener();
    let host = thread::spawn(move || {
        let mut conn = listener.accept().expect("可接受连接");
        accept_client(&mut conn, START_FEN, None).expect("房主握手成功");

        let Message::MoveRequest { mv } = conn.recv().expect("收到第一条走子") else {
            panic!("期望收到 move_request");
        };
        assert_eq!(mv, "a3a4");
        conn.send(&Message::MoveAccepted {
            mv,
            fen: AFTER_FEN.to_owned(),
            status: GameStatus::Check,
        })
        .expect("可回执");

        let Message::MoveRequest { mv } = conn.recv().expect("收到第二条走子") else {
            panic!("期望收到 move_request");
        };
        assert_eq!(mv, "b3b4");
        conn.send(&Message::MoveRejected {
            mv,
            reason: "该走法不合法".to_owned(),
        })
        .expect("可回执");

        // 连续两条消息应分别到达，不能粘连。
        assert_eq!(
            conn.recv().expect("收到消息一"),
            Message::Error {
                message: "一".to_owned()
            }
        );
        assert_eq!(
            conn.recv().expect("收到消息二"),
            Message::Error {
                message: "二".to_owned()
            }
        );
    });

    let mut conn = connect(addr).expect("可连接房主");
    let join = join_game(&mut conn, None).expect("客户端握手成功");
    assert_eq!(join.color, Side::Black);

    conn.send(&Message::MoveRequest {
        mv: "a3a4".to_owned(),
    })
    .expect("可发送走子");
    let Message::MoveAccepted { mv, fen, status } = conn.recv().expect("收到回执") else {
        panic!("期望收到 move_accepted");
    };
    assert_eq!(mv, "a3a4");
    assert_eq!(fen, AFTER_FEN);
    assert_eq!(status, GameStatus::Check);

    conn.send(&Message::MoveRequest {
        mv: "b3b4".to_owned(),
    })
    .expect("可发送走子");
    let Message::MoveRejected { mv, reason } = conn.recv().expect("收到拒绝") else {
        panic!("期望收到 move_rejected");
    };
    assert_eq!(mv, "b3b4");
    assert_eq!(reason, "该走法不合法");

    conn.send(&Message::Error {
        message: "一".to_owned(),
    })
    .expect("可发送消息一");
    conn.send(&Message::Error {
        message: "二".to_owned(),
    })
    .expect("可发送消息二");

    host.join().expect("房主线程正常结束");
}

#[test]
fn version_mismatch_is_reported() {
    let (listener, addr) = listener();
    let host = thread::spawn(move || {
        let mut conn = listener.accept().expect("可接受连接");
        let err = accept_client(&mut conn, START_FEN, None).expect_err("版本不符应失败");
        assert!(
            matches!(
                err,
                NetError::VersionMismatch { local, remote }
                    if local == PROTOCOL_VERSION && remote == 99
            ),
            "实际为 {err:?}"
        );
    });

    let mut conn = connect(addr).expect("可连接房主");
    conn.send(&Message::ClientHello {
        version: 99,
        name: None,
    })
    .expect("可发送 client_hello");

    let Message::Error { message } = conn.recv().expect("收到错误") else {
        panic!("期望收到 error");
    };
    assert!(!message.is_empty());

    host.join().expect("房主线程正常结束");
}

#[test]
fn disconnect_is_detected() {
    let (listener, addr) = listener();
    let host = thread::spawn(move || {
        let mut conn = listener.accept().expect("可接受连接");
        accept_client(&mut conn, START_FEN, None).expect("房主握手成功");
        // 线程结束后 conn 被丢弃，模拟房主断线。
    });

    let mut conn = connect(addr).expect("可连接房主");
    join_game(&mut conn, None).expect("客户端握手成功");
    host.join().expect("房主线程正常结束");

    match conn.recv() {
        Err(NetError::Disconnected) => {}
        other => panic!("期望断开错误，实际为 {other:?}"),
    }

    // 对端已关闭，写入最终应报错而不是 panic。
    let mut send_failed = false;
    for _ in 0..100 {
        if conn
            .send(&Message::Error {
                message: "探活".to_owned(),
            })
            .is_err()
        {
            send_failed = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(send_failed, "对端关闭后 send 应返回 IO 错误");
}
