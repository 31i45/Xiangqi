//! 联机握手前的身份签名认证。
//!
//! `xq-net` 只负责传输与白名单消息，不认识设备身份；因此认证放在本层，
//! 通过 [`Message::AuthRequest`] / [`Message::AuthResponse`] 在正式握手前完成：
//!
//! 1. 客户端生成一次性随机数 `nonce`，签名 `xq-auth-v1|client|<nonce>` 并连同
//!    设备标识、公钥一起发送；
//! 2. 房主校验签名与设备标识一致后，签名 `xq-auth-v1|host|<nonce>` 回显 `nonce`；
//! 3. 客户端校验回显随机数与房主签名，双方各自得到对端的设备身份。
//!
//! 该流程证明双方持有对应私钥，但不在本层维护信任库，首次见面的身份仍需上层
//! 决定是否信任。

use xq_identity::{Identity, device_id_from_public_key, random_nonce, verify_hex};
use xq_net::{Message, NetError, Transport};

/// 认证签名覆盖的消息前缀。
pub const AUTH_NAMESPACE: &str = "xq-auth-v1";

/// 认证通过后得到的对端设备身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    /// 设备标识。
    pub device_id: String,
    /// 设备公钥（十六进制）。
    pub public_key_hex: String,
}

/// 客户端侧认证：发送签名挑战并校验房主应答。
pub fn authenticate_client<T: Transport>(
    conn: &mut T,
    identity: &Identity,
) -> Result<PeerIdentity, NetError> {
    let nonce = random_nonce().map_err(|err| NetError::Protocol(err.to_string()))?;
    let signature = identity.sign_hex(client_message(&nonce).as_bytes());
    conn.send(&Message::AuthRequest {
        nonce: nonce.clone(),
        device_id: identity.device_id().to_owned(),
        public_key_hex: identity.public_key_hex().to_owned(),
        signature_hex: signature,
    })?;

    match conn.recv()? {
        Message::AuthResponse {
            nonce: echoed,
            device_id,
            public_key_hex,
            signature_hex,
        } => {
            if echoed != nonce {
                return Err(protocol_error("房主认证应答的随机数不一致"));
            }
            verify_peer(
                &device_id,
                &public_key_hex,
                &host_message(&nonce),
                &signature_hex,
            )
            .map_err(protocol_error)?;
            Ok(PeerIdentity {
                device_id,
                public_key_hex,
            })
        }
        Message::AuthRejected { reason } => {
            Err(protocol_error(format!("房主拒绝身份认证：{reason}")))
        }
        other => Err(protocol_error(format!(
            "认证期望 auth_response，实际收到 {other:?}"
        ))),
    }
}

/// 房主侧认证：校验客户端签名，并回签同一随机数。
pub fn authenticate_host<T: Transport>(
    conn: &mut T,
    identity: &Identity,
) -> Result<PeerIdentity, NetError> {
    let (nonce, device_id, public_key_hex) = match conn.recv()? {
        Message::AuthRequest {
            nonce,
            device_id,
            public_key_hex,
            signature_hex,
        } => {
            if let Err(reason) = verify_peer(
                &device_id,
                &public_key_hex,
                &client_message(&nonce),
                &signature_hex,
            ) {
                let _ = conn.send(&Message::AuthRejected {
                    reason: reason.clone(),
                });
                return Err(protocol_error(reason));
            }
            (nonce, device_id, public_key_hex)
        }
        Message::AuthRejected { reason } => {
            return Err(protocol_error(format!("客户端拒绝身份认证：{reason}")));
        }
        other => {
            return Err(protocol_error(format!(
                "认证期望 auth_request，实际收到 {other:?}"
            )));
        }
    };

    let signature = identity.sign_hex(host_message(&nonce).as_bytes());
    conn.send(&Message::AuthResponse {
        nonce,
        device_id: identity.device_id().to_owned(),
        public_key_hex: identity.public_key_hex().to_owned(),
        signature_hex: signature,
    })?;
    Ok(PeerIdentity {
        device_id,
        public_key_hex,
    })
}

/// 客户端签名的消息内容。
fn client_message(nonce: &str) -> String {
    format!("{AUTH_NAMESPACE}|client|{nonce}")
}

/// 房主签名的消息内容。
fn host_message(nonce: &str) -> String {
    format!("{AUTH_NAMESPACE}|host|{nonce}")
}

/// 校验签名有效且设备标识确实由该公钥导出。
fn verify_peer(
    device_id: &str,
    public_key_hex: &str,
    message: &str,
    signature_hex: &str,
) -> Result<(), String> {
    if !verify_hex(public_key_hex, message.as_bytes(), signature_hex) {
        return Err("身份签名校验失败".to_owned());
    }
    match device_id_from_public_key(public_key_hex) {
        Some(expected) if expected == device_id => Ok(()),
        _ => Err("设备标识与公钥不一致".to_owned()),
    }
}

fn protocol_error(message: impl Into<String>) -> NetError {
    NetError::Protocol(message.into())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use xq_identity::Identity;
    use xq_net::{Message, NetError, Transport, memory_pair};

    use super::{authenticate_client, authenticate_host};

    /// 创建临时身份目录；返回身份与目录路径供清理。
    fn identity(tag: &str) -> (Identity, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间正常")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("xq-play-auth-{tag}-{}-{nanos}", std::process::id()));
        let identity = Identity::load_or_create_in(&dir).expect("可创建身份");
        (identity, dir)
    }

    #[test]
    fn client_and_host_authenticate_each_other() {
        let (client_id, client_dir) = identity("client");
        let (host_id, host_dir) = identity("host");
        let client_expected = host_id.device_id().to_owned();
        let host_public = host_id.public_key_hex().to_owned();
        let host_expected = client_id.device_id().to_owned();

        let (mut client_conn, mut host_conn) = memory_pair();
        let (host_ready_tx, host_ready_rx) = mpsc::channel();
        let host_thread = thread::spawn(move || {
            host_ready_tx.send(()).expect("通知已就绪");
            authenticate_host(&mut host_conn, &host_id)
        });
        host_ready_rx.recv().expect("房主就绪");

        let peer = authenticate_client(&mut client_conn, &client_id).expect("客户端认证成功");
        assert_eq!(peer.device_id, client_expected);
        assert_eq!(peer.public_key_hex, host_public);

        let peer = host_thread
            .join()
            .expect("房主线程正常结束")
            .expect("房主认证成功");
        assert_eq!(peer.device_id, host_expected);

        let _ = fs::remove_dir_all(client_dir);
        let _ = fs::remove_dir_all(host_dir);
    }

    #[test]
    fn tampered_signature_is_rejected() {
        let (client_id, client_dir) = identity("tamper-client");
        let (host_id, host_dir) = identity("tamper-host");
        let (mut client_conn, mut host_conn) = memory_pair();

        let host_thread = thread::spawn(move || authenticate_host(&mut host_conn, &host_id));
        // 直接伪造一个签名无效的请求。
        client_conn
            .send(&Message::AuthRequest {
                nonce: "nonce".to_owned(),
                device_id: client_id.device_id().to_owned(),
                public_key_hex: client_id.public_key_hex().to_owned(),
                signature_hex: "00".to_owned(),
            })
            .expect("可发送伪造请求");
        let Message::AuthRejected { .. } = client_conn.recv().expect("应收到拒绝") else {
            panic!("期望 auth_rejected");
        };
        let result = host_thread.join().expect("房主线程正常结束");
        assert!(matches!(result, Err(NetError::Protocol(_))));

        let _ = fs::remove_dir_all(client_dir);
        let _ = fs::remove_dir_all(host_dir);
    }

    #[test]
    fn bad_nonce_echo_is_rejected() {
        let (client_id, client_dir) = identity("echo-client");
        let device_id = client_id.device_id().to_owned();
        let public_key_hex = client_id.public_key_hex().to_owned();
        let signature_hex = client_id.sign_hex(b"whatever");
        let (mut client_conn, mut host_conn) = memory_pair();

        let attacker = thread::spawn(move || {
            let Message::AuthRequest { nonce, .. } = host_conn.recv().expect("收到请求") else {
                panic!("期望 auth_request");
            };
            host_conn
                .send(&Message::AuthResponse {
                    nonce: format!("{nonce}0"),
                    device_id,
                    public_key_hex,
                    signature_hex,
                })
                .expect("可发送应答");
        });

        let result = authenticate_client(&mut client_conn, &client_id);
        assert!(matches!(result, Err(NetError::Protocol(_))));
        attacker.join().expect("攻击者线程结束");

        let _ = fs::remove_dir_all(client_dir);
    }

    #[test]
    fn authentication_round_trip_finishes_quickly() {
        let (client_id, client_dir) = identity("timing-client");
        let (host_id, host_dir) = identity("timing-host");
        let (mut client_conn, mut host_conn) = memory_pair();
        let started = std::time::Instant::now();
        let host_thread = thread::spawn(move || authenticate_host(&mut host_conn, &host_id));
        authenticate_client(&mut client_conn, &client_id).expect("客户端认证");
        host_thread.join().expect("房主线程").expect("房主认证");
        assert!(started.elapsed() < Duration::from_secs(2));

        let _ = fs::remove_dir_all(client_dir);
        let _ = fs::remove_dir_all(host_dir);
    }
}
