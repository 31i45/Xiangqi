//! 回环上的端到端匹配测试：配对、直连对局、超时与关闭。
//!
//! 所有等待都由套接字读超时或通道超时驱动，不使用 sleep 轮询。

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use xq_hub::{
    HubConfig, HubHandle, HubMessage, HubRole, HubServer, Match, MatchedClient, MatchedHost,
    RelayMatch, RelayPeer, quick_match_relay_with_timeout, quick_match_with_timeout,
};
use xq_net::{GameStatus, Message, Side, accept_client, join_game};

const START_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w";
const AFTER_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/1P1P1P1P1/1C5C1/9/RNBAKABNR b";

/// 绑定回环端口并启动 hub。
fn start_hub(config: HubConfig) -> (SocketAddr, HubHandle) {
    let server = HubServer::bind_with_config("127.0.0.1:0", config).expect("可绑定 hub");
    let addr = server.local_addr().expect("可读取 hub 地址");
    (addr, server.spawn())
}

/// 把并发返回的两个匹配结果归一成一房主一客户端。
fn split_pair(first: Match, second: Match) -> (MatchedHost, MatchedClient) {
    match (first, second) {
        (Match::Host(host), Match::Client(client)) | (Match::Client(client), Match::Host(host)) => {
            (host, client)
        }
        _ => panic!("必须恰好得到一名房主与一名客户端"),
    }
}

/// 在已配对的房主与客户端之间完成握手并交换一手棋。
fn play_one_move(host: MatchedHost, client: MatchedClient) {
    let host_thread = thread::spawn(move || {
        let mut conn = host.listener.accept().expect("客户端应直连房主");
        let info =
            accept_client(&mut conn, START_FEN, Some("房主".to_owned())).expect("房主握手成功");
        assert_eq!(info.name.as_deref(), Some("客户端"));

        let Message::MoveRequest { mv } = conn.recv().expect("房主收到走子") else {
            panic!("期望收到 move_request");
        };
        assert_eq!(mv, "a3a4");
        conn.send(&Message::MoveAccepted {
            mv,
            fen: AFTER_FEN.to_owned(),
            status: GameStatus::Ongoing,
        })
        .expect("房主可回执");
    });

    let mut conn = client.conn;
    let join = join_game(&mut conn, Some("客户端".to_owned())).expect("客户端握手成功");
    assert_eq!(join.color, Side::Black);
    assert_eq!(join.fen, START_FEN);
    assert_eq!(join.host_name.as_deref(), Some("房主"));

    conn.send(&Message::MoveRequest {
        mv: "a3a4".to_owned(),
    })
    .expect("客户端可发送走子");
    let Message::MoveAccepted { mv, fen, status } = conn.recv().expect("客户端收到回执")
    else {
        panic!("期望收到 move_accepted");
    };
    assert_eq!(mv, "a3a4");
    assert_eq!(fen, AFTER_FEN);
    assert_eq!(status, GameStatus::Ongoing);

    host_thread.join().expect("房主线程正常结束");
}

/// 把并发返回的两个中继匹配结果归一成一房主一客户端。
fn split_relay_pair(first: RelayMatch, second: RelayMatch) -> (RelayPeer, RelayPeer) {
    match (first, second) {
        (RelayMatch::Host(host), RelayMatch::Client(client))
        | (RelayMatch::Client(client), RelayMatch::Host(host)) => (host, client),
        _ => panic!("必须恰好得到一名房主与一名客户端"),
    }
}

#[test]
fn relay_pair_forwards_game_bytes() {
    let (addr, hub) = start_hub(HubConfig::default());
    let endpoint = addr.to_string();

    let first_addr = endpoint.clone();
    let first = thread::spawn(move || {
        quick_match_relay_with_timeout(&first_addr, Some("甲".to_owned()), Duration::from_secs(5))
            .expect("第一次中继匹配成功")
    });
    let second_addr = endpoint.clone();
    let second = thread::spawn(move || {
        quick_match_relay_with_timeout(&second_addr, Some("乙".to_owned()), Duration::from_secs(5))
            .expect("第二次中继匹配成功")
    });

    let (host, client) = split_relay_pair(
        first.join().expect("第一次匹配线程正常结束"),
        second.join().expect("第二次匹配线程正常结束"),
    );

    // 中继配对后，双方在各自的 hub 连接上直接跑 xq-net 握手与对局。
    let host_thread = thread::spawn(move || {
        let mut conn = host.conn;
        let info =
            accept_client(&mut conn, START_FEN, Some("房主".to_owned())).expect("房主握手成功");
        assert_eq!(info.name.as_deref(), Some("客户端"));

        let Message::MoveRequest { mv } = conn.recv().expect("房主收到走子") else {
            panic!("期望收到 move_request");
        };
        assert_eq!(mv, "a3a4");
        conn.send(&Message::MoveAccepted {
            mv,
            fen: AFTER_FEN.to_owned(),
            status: GameStatus::Ongoing,
        })
        .expect("房主可回执");
    });

    let mut conn = client.conn;
    let join = join_game(&mut conn, Some("客户端".to_owned())).expect("客户端握手成功");
    assert_eq!(join.color, Side::Black);
    assert_eq!(join.fen, START_FEN);
    conn.send(&Message::MoveRequest {
        mv: "a3a4".to_owned(),
    })
    .expect("客户端可发送走子");
    let Message::MoveAccepted { mv, fen, status } = conn.recv().expect("客户端收到回执")
    else {
        panic!("期望收到 move_accepted");
    };
    assert_eq!(mv, "a3a4");
    assert_eq!(fen, AFTER_FEN);
    assert_eq!(status, GameStatus::Ongoing);

    host_thread.join().expect("房主线程正常结束");
    hub.shutdown();
}

#[test]
fn pairs_two_clients_and_exchanges_a_move() {
    let (addr, hub) = start_hub(HubConfig::default());
    let endpoint = addr.to_string();

    let first = {
        let endpoint = endpoint.clone();
        thread::spawn(move || {
            quick_match_with_timeout(
                &endpoint,
                Some("玩家一".to_owned()),
                Duration::from_secs(10),
            )
            .expect("玩家一匹配成功")
        })
    };
    let second = {
        let endpoint = endpoint.clone();
        thread::spawn(move || {
            quick_match_with_timeout(
                &endpoint,
                Some("玩家二".to_owned()),
                Duration::from_secs(10),
            )
            .expect("玩家二匹配成功")
        })
    };

    let (host, client) = split_pair(
        first.join().expect("线程正常结束"),
        second.join().expect("线程正常结束"),
    );
    assert_eq!(host.room, client.room, "双方应处于同一房间");

    play_one_move(host, client);
    hub.shutdown();
}

#[test]
fn third_client_times_out_without_disturbing_pair() {
    let config = HubConfig {
        host_ready_timeout: Duration::from_secs(5),
        queue_timeout: Duration::from_secs(1),
    };
    let (addr, hub) = start_hub(config);
    let endpoint = addr.to_string();

    let first = {
        let endpoint = endpoint.clone();
        thread::spawn(move || {
            quick_match_with_timeout(&endpoint, None, Duration::from_secs(10))
                .expect("玩家一匹配成功")
        })
    };
    let second = {
        let endpoint = endpoint.clone();
        thread::spawn(move || {
            quick_match_with_timeout(&endpoint, None, Duration::from_secs(10))
                .expect("玩家二匹配成功")
        })
    };
    let (host, client) = split_pair(
        first.join().expect("线程正常结束"),
        second.join().expect("线程正常结束"),
    );
    assert_eq!(host.room, client.room);

    // 第三名在两人配对后加入：排队超时并收到明确错误。
    let started = Instant::now();
    let result =
        quick_match_with_timeout(&endpoint, Some("第三名".to_owned()), Duration::from_secs(5));
    let elapsed = started.elapsed();
    let err = match result {
        Ok(_) => panic!("第三名不应匹配成功"),
        Err(err) => err,
    };
    assert!(
        elapsed >= Duration::from_millis(800),
        "第三名不应立即返回，实际等待 {elapsed:?}"
    );
    assert!(
        err.to_string().contains("超时"),
        "错误信息应说明超时：{err}"
    );

    // 已配对的两端不受影响，仍可完成握手与走子。
    play_one_move(host, client);
    hub.shutdown();
}

#[test]
fn host_ready_timeout_notifies_both_sides() {
    let config = HubConfig {
        host_ready_timeout: Duration::from_millis(300),
        queue_timeout: Duration::from_secs(5),
    };
    let started = Instant::now();
    let (addr, hub) = start_hub(config);

    // 两个假客户端都只发 queue，谁被 hub 先处理谁就是房主；二者都不上报端口。
    let mut first = FakeClient::connect(addr, Duration::from_secs(5));
    first.send(&HubMessage::Queue {
        name: Some("假房主".to_owned()),
        relay: false,
    });
    let mut second = FakeClient::connect(addr, Duration::from_secs(5));
    second.send(&HubMessage::Queue {
        name: None,
        relay: false,
    });

    let first_assigned = first.recv().expect("第一名收到指派");
    let second_assigned = second.recv().expect("第二名收到指派");
    let mut roles = Vec::new();
    for message in [&first_assigned, &second_assigned] {
        match message {
            HubMessage::Assigned { role, .. } => roles.push(*role),
            other => panic!("期望 assigned，实际为 {other:?}"),
        }
    }
    assert!(
        roles.contains(&HubRole::Host) && roles.contains(&HubRole::Client),
        "应分配一房主一客户端，实际为 {roles:?}"
    );

    let first_reply = first.recv().expect("第一名收到错误");
    let second_reply = second.recv().expect("第二名收到错误");
    // 超时从假房主开始等待时起算，最短也不会早于测试开始后 300ms。
    assert!(
        started.elapsed() >= Duration::from_millis(280),
        "应在 HostReady 超时后才回报，实际等待 {:?}",
        started.elapsed()
    );
    for reply in [&first_reply, &second_reply] {
        let HubMessage::Error { message } = reply else {
            panic!("期望 error，实际为 {reply:?}");
        };
        assert!(message.contains("超时"), "错误信息应说明超时：{message}");
    }

    hub.shutdown();
}

#[test]
fn invalid_first_message_is_rejected_and_connection_closed() {
    let (addr, hub) = start_hub(HubConfig::default());
    let mut fake = FakeClient::connect(addr, Duration::from_secs(5));
    // 直接上报端口属于顺序非法。
    fake.send(&HubMessage::HostReady {
        room: "room-x".to_owned(),
        port: 1,
    });
    match fake.recv() {
        Ok(HubMessage::Error { .. }) => {}
        other => panic!("应收到 error，实际为 {other:?}"),
    }
    // hub 回完错误后必须关闭连接，避免客户端继续等待。
    match fake.recv() {
        Err(err) => assert_eq!(
            err.kind(),
            io::ErrorKind::UnexpectedEof,
            "hub 应关闭连接，实际错误 {err:?}"
        ),
        Ok(message) => panic!("错误后不应再有消息，实际 {message:?}"),
    }
    hub.shutdown();
}

#[test]
fn quick_match_fails_fast_when_hub_unreachable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("可临时绑定");
    let addr = listener.local_addr().expect("可读地址");
    drop(listener); // 关闭端口，使连接被立即拒绝。

    let started = Instant::now();
    let err = quick_match_with_timeout(&addr.to_string(), None, Duration::from_secs(5))
        .err()
        .expect("不可达的 hub 不应匹配成功");
    // Windows 对本机拒绝连接本身可能重试约 2 秒；这里只验证连接被有界超时兜住，
    // 不会像无超时的 connect 那样长时间挂起。
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "连接失败应快速返回，实际等待 {:?}（{err}）",
        started.elapsed()
    );
}

#[test]
fn shutdown_stops_accepting_connections() {
    let (addr, hub) = start_hub(HubConfig::default());
    hub.shutdown();

    assert!(
        TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err(),
        "关闭后不应再接受连接"
    );

    match HubServer::bind(addr) {
        Ok(server) => {
            server.local_addr().expect("可读取重新绑定的地址");
        }
        Err(err) => panic!("关闭后端口应可重新绑定：{err}"),
    }
}

/// 测试用的裸协议客户端，直接收发 [`HubMessage`]。
struct FakeClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl FakeClient {
    fn connect(addr: SocketAddr, read_timeout: Duration) -> Self {
        let stream = TcpStream::connect(addr).expect("可连接 hub");
        stream
            .set_read_timeout(Some(read_timeout))
            .expect("可设置读超时");
        let writer = stream.try_clone().expect("可克隆写端");
        Self {
            reader: BufReader::new(stream),
            writer,
        }
    }

    fn send(&mut self, message: &HubMessage) {
        let line = message.encode().expect("可编码");
        self.writer.write_all(line.as_bytes()).expect("可写入");
        self.writer.flush().expect("可刷新");
    }

    fn recv(&mut self) -> io::Result<HubMessage> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "hub 已关闭连接",
            ));
        }
        HubMessage::decode(&line).map_err(io::Error::other)
    }
}
