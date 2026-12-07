//! Web Push delivery: RFC 8291 payload encryption with RFC 8292 VAPID authorization.

use std::{path::Path, sync::Arc, time::Duration};

use aes_gcm::{Aes128Gcm, KeyInit as _, aead::Aead as _};
use anyhow::{Context as _, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer as _},
    elliptic_curve::sec1::ToEncodedPoint as _,
};
use rand_core::OsRng;
use serde::Deserialize;
use sha2::Sha256;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const RECORD_SIZE: u32 = 4096;
const MAX_PAYLOAD_BYTES: usize = 3000;

#[derive(Clone)]
pub struct Vapid {
    key: Arc<SigningKey>,
    public: Arc<[u8]>,
}

impl Vapid {
    pub async fn load_or_create(directory: &Path) -> Result<Self> {
        let path = directory.join("vapid.key");
        let secret = match tokio::fs::read(&path).await {
            Ok(bytes) => SecretKey::from_slice(&bytes).context("the VAPID key file is corrupt")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let secret = SecretKey::random(&mut OsRng);
                tokio::fs::create_dir_all(directory)
                    .await
                    .with_context(|| format!("failed to create {}", directory.display()))?;
                tokio::fs::write(&path, secret.to_bytes().as_slice())
                    .await
                    .with_context(|| format!("failed to write {}", path.display()))?;
                restrict_permissions(&path).await?;
                secret
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        let public = secret
            .public_key()
            .to_encoded_point(false)
            .as_bytes()
            .into();
        Ok(Self {
            key: Arc::new(SigningKey::from(secret)),
            public,
        })
    }

    pub fn public_key_base64(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.public)
    }

    fn authorization(&self, audience: &str) -> Result<String> {
        let expires = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
            + 12 * 60 * 60;
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(
            serde_json::json!({
                "aud": audience,
                "exp": expires,
                "sub": "https://github.com/luokyme/ade",
            })
            .to_string(),
        );
        let unsigned = format!("{header}.{claims}");
        let signature: Signature = self.key.sign(unsigned.as_bytes());
        let token = format!(
            "{unsigned}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        );
        Ok(format!("vapid t={token}, k={}", self.public_key_base64()))
    }
}

#[cfg(unix)]
async fn restrict_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .await
        .with_context(|| format!("failed to restrict {}", path.display()))
}

#[cfg(not(unix))]
async fn restrict_permissions(_: &Path) -> Result<()> {
    Ok(())
}

#[derive(Deserialize)]
pub struct PushRequest {
    pub subscription: Subscription,
    payload: serde_json::Value,
}

#[derive(Deserialize)]
pub struct Subscription {
    pub endpoint: String,
    keys: SubscriptionKeys,
}

#[derive(Deserialize)]
struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}

fn decode_base64(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .context("invalid base64")
}

fn encrypt(subscription: &Subscription, plaintext: &[u8]) -> Result<Vec<u8>> {
    encrypt_with(
        subscription,
        plaintext,
        &SecretKey::random(&mut OsRng),
        rand::random(),
    )
}

fn encrypt_with(
    subscription: &Subscription,
    plaintext: &[u8],
    ephemeral: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>> {
    let receiver_bytes = decode_base64(&subscription.keys.p256dh)?;
    let receiver = PublicKey::from_sec1_bytes(&receiver_bytes).context("invalid p256dh key")?;
    let auth = decode_base64(&subscription.keys.auth)?;

    let sender_public = ephemeral.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), receiver.as_affine());

    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(&receiver_bytes);
    key_info.extend_from_slice(sender_public.as_bytes());
    let mut input_key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&auth), shared.raw_secret_bytes().as_slice())
        .expand(&key_info, &mut input_key)
        .map_err(|_| anyhow!("HKDF expand failed"))?;

    let content = Hkdf::<Sha256>::new(Some(&salt), &input_key);
    let mut content_key = [0u8; 16];
    let mut nonce = [0u8; 12];
    content
        .expand(b"Content-Encoding: aes128gcm\0", &mut content_key)
        .map_err(|_| anyhow!("HKDF expand failed"))?;
    content
        .expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|_| anyhow!("HKDF expand failed"))?;

    let mut record = plaintext.to_vec();
    record.push(2);
    let cipher = Aes128Gcm::new_from_slice(&content_key).map_err(|_| anyhow!("bad key length"))?;
    let ciphertext = cipher
        .encrypt(&nonce.into(), record.as_slice())
        .map_err(|_| anyhow!("payload encryption failed"))?;

    let sender_bytes = sender_public.as_bytes();
    let mut body = Vec::with_capacity(16 + 4 + 1 + sender_bytes.len() + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(u8::try_from(sender_bytes.len())?);
    body.extend_from_slice(sender_bytes);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

/// Returns the push service's HTTP status.
pub async fn send(vapid: &Vapid, request: &PushRequest) -> Result<u16> {
    let endpoint = request.subscription.endpoint.as_str();
    let rest = endpoint
        .strip_prefix("https://")
        .context("push endpoint must use https")?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().context("invalid port")?),
        None => (authority, 443),
    };
    let payload = serde_json::to_vec(&request.payload)?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        bail!("push payload too large");
    }
    let body = encrypt(&request.subscription, &payload)?;
    let authorization = vapid.authorization(&format!("https://{authority}"))?;

    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let server_name =
        rustls::pki_types::ServerName::try_from(host.to_string()).context("invalid push host")?;

    let exchange = async {
        let tcp = tokio::net::TcpStream::connect((host, port)).await?;
        let mut tls = connector.connect(server_name, tcp).await?;
        let header = format!(
            "POST {path} HTTP/1.1\r\nHost: {authority}\r\nTTL: 86400\r\nUrgency: high\r\nContent-Encoding: aes128gcm\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nAuthorization: {authorization}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        tls.write_all(header.as_bytes()).await?;
        tls.write_all(&body).await?;
        tls.flush().await?;
        let mut response = Vec::new();
        let mut chunk = [0u8; 1024];
        while !response.windows(2).any(|window| window == b"\r\n") {
            let read = tls.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(chunk.get(..read).unwrap_or_default());
        }
        anyhow::Ok(response)
    };
    let response = tokio::time::timeout(Duration::from_secs(20), exchange)
        .await
        .context("push request timed out")??;
    let status_line = String::from_utf8_lossy(&response);
    let status_line = status_line.lines().next().unwrap_or_default();
    let status = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .context("push service sent no status")?;
    if !(200..300).contains(&status) {
        log::warn!("push service answered {status_line}");
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example from RFC 8291, appendix A.
    #[test]
    fn encrypts_the_rfc_8291_example() -> Result<()> {
        let subscription = Subscription {
            endpoint: "https://push.example.net/push/JzLQ3raZJfFBR0aqvOMsLrt54w4rJUsV".into(),
            keys: SubscriptionKeys {
                p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
            },
        };
        let sender = SecretKey::from_slice(&decode_base64(
            "yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw",
        )?)?;
        let salt: [u8; 16] = decode_base64("DGv6ra1nlYgDCS1FRnbzlw")?
            .try_into()
            .map_err(|_| anyhow!("salt length"))?;
        let body = encrypt_with(
            &subscription,
            b"When I grow up, I want to be a watermelon",
            &sender,
            salt,
        )?;
        assert_eq!(
            URL_SAFE_NO_PAD.encode(body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
        Ok(())
    }
}
