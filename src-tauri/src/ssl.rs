//! 站点 HTTPS 自签证书生成（ECDSA P-256 / SHA-256，本地开发用）。
//!
//! 仅依赖已有的 `ring`（无外部工具依赖）：自行拼装最小 X.509 v3 DER，
//! 包含 SubjectAltName（站点全部域名 + 127.0.0.1），有效期 825 天。

use std::path::PathBuf;

use crate::error::AppError;
use crate::state::AppState;

pub struct CertPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
}

fn ssl_dir(state: &AppState, site_id: &str) -> PathBuf {
    state.paths.config.join("ssl").join(site_id)
}

/// 确保证书存在且覆盖当前站点域名；域名变化或文件缺失时自动重新生成。
pub fn ensure_site_cert(
    state: &AppState,
    site_id: &str,
    hosts: &[String],
) -> Result<CertPaths, AppError> {
    let dir = ssl_dir(state, site_id);
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    let meta = dir.join("hosts.json");

    let mut names: Vec<String> = hosts
        .iter()
        .map(|h| h.trim().to_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    if names.is_empty() {
        names.push("localhost".to_string());
    }
    names.sort();
    names.dedup();

    let meta_ok = std::fs::read_to_string(&meta)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .map(|old| old == names)
        .unwrap_or(false);
    if meta_ok && cert.is_file() && key.is_file() {
        return Ok(CertPaths { cert, key });
    }

    let (cert_pem, key_pem) = generate_self_signed(&names)?;
    std::fs::create_dir_all(&dir).map_err(|e| AppError::io(&dir, e))?;
    std::fs::write(&cert, cert_pem.as_bytes()).map_err(|e| AppError::io(&cert, e))?;
    std::fs::write(&key, key_pem.as_bytes()).map_err(|e| AppError::io(&key, e))?;
    let meta_json = serde_json::to_vec_pretty(&names)?;
    std::fs::write(&meta, meta_json).map_err(|e| AppError::io(&meta, e))?;
    Ok(CertPaths { cert, key })
}

/// 生成自签名证书与 PKCS#8 私钥（均为 PEM）。
pub fn generate_self_signed(hosts: &[String]) -> Result<(String, String), AppError> {
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| AppError::runtime("生成 HTTPS 密钥失败"))?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| AppError::runtime("加载 HTTPS 密钥失败"))?;

    let cn = hosts
        .first()
        .map(|s| s.as_str())
        .unwrap_or("localhost")
        .chars()
        .take(60)
        .collect::<String>();

    // ECDSA P-256 / SHA-256
    const OID_EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
    const OID_PRIME256V1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
    const OID_ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
    const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13];
    const OID_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x0F];
    const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x25];
    const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1D, 0x11];
    const OID_SERVER_AUTH: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

    let alg_sig = seq(&[oid(OID_ECDSA_SHA256)]);

    let now = chrono::Utc::now();
    let not_before = (now - chrono::Duration::days(1))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let not_after = (now + chrono::Duration::days(825))
        .format("%y%m%d%H%M%SZ")
        .to_string();

    let serial_src = uuid::Uuid::new_v4();
    let mut serial = serial_src.as_bytes().to_vec();
    serial[0] &= 0x7F;
    if serial[0] == 0 {
        serial[0] = 1;
    }

    let issuer = name_cn("PHPDevo Local Development");
    let subject = name_cn(&cn);

    let pubkey = pair.public_key().as_ref();
    let spki = seq(&[
        seq(&[oid(OID_EC_PUBLIC_KEY), oid(OID_PRIME256V1)]),
        bit_string(pubkey),
    ]);

    // SAN：站点域名（dNSName）+ 127.0.0.1（iPAddress）
    let mut san_items: Vec<Vec<u8>> = Vec::new();
    for h in hosts {
        let h = h.trim();
        if !h.is_empty() {
            san_items.push(tlv(0x82, h.as_bytes()));
        }
    }
    san_items.push(tlv(0x87, &[127, 0, 0, 1]));
    let san_value = seq(&san_items);

    let extensions = seq(&[
        extension(OID_BASIC_CONSTRAINTS, true, &seq(&[])),
        extension(OID_KEY_USAGE, true, &tlv(0x03, &[0x07, 0x80])),
        extension(OID_EXT_KEY_USAGE, false, &seq(&[oid(OID_SERVER_AUTH)])),
        extension(OID_SUBJECT_ALT_NAME, false, &san_value),
    ]);

    let tbs = seq(&[
        tlv(0xA0, &integer(&[2])), // version v3
        integer(&serial),
        alg_sig.clone(),
        issuer,
        seq(&[utc_time(&not_before), utc_time(&not_after)]),
        subject,
        spki,
        tlv(0xA3, &extensions),
    ]);

    let sig = pair
        .sign(&rng, &tbs)
        .map_err(|_| AppError::runtime("签发 HTTPS 证书失败"))?;
    let cert_der = seq(&[tbs, alg_sig, bit_string(sig.as_ref())]);

    let cert_pem = pem_encode("CERTIFICATE", &cert_der);
    let key_pem = pem_encode("PRIVATE KEY", pkcs8.as_ref());
    Ok((cert_pem, key_pem))
}

fn pem_encode(label: &str, der: &[u8]) -> String {
    let b64 = base64_encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

// ---------- 最小 DER 编码器 ----------

fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        return vec![len as u8];
    }
    let mut bytes = Vec::new();
    let mut n = len;
    while n > 0 {
        bytes.push((n & 0xFF) as u8);
        n >>= 8;
    }
    bytes.reverse();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend(der_len(content.len()));
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut content = Vec::new();
    for p in parts {
        content.extend_from_slice(p);
    }
    tlv(0x30, &content)
}

fn set(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut content = Vec::new();
    for p in parts {
        content.extend_from_slice(p);
    }
    tlv(0x31, &content)
}

fn integer(bytes: &[u8]) -> Vec<u8> {
    let mut content: Vec<u8> = Vec::with_capacity(bytes.len() + 1);
    if bytes.first().map(|b| b & 0x80 != 0).unwrap_or(false) {
        content.push(0);
    }
    content.extend_from_slice(bytes);
    tlv(0x02, &content)
}

fn oid(encoded: &[u8]) -> Vec<u8> {
    tlv(0x06, encoded)
}

fn utf8_string(s: &str) -> Vec<u8> {
    tlv(0x0C, s.as_bytes())
}

fn bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut content = Vec::with_capacity(bytes.len() + 1);
    content.push(0);
    content.extend_from_slice(bytes);
    tlv(0x03, &content)
}

fn utc_time(s: &str) -> Vec<u8> {
    tlv(0x17, s.as_bytes())
}

fn name_cn(cn: &str) -> Vec<u8> {
    seq(&[set(&[seq(&[oid(&[0x55, 0x04, 0x03]), utf8_string(cn)])])])
}

fn extension(oid_bytes: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let mut parts = vec![oid(oid_bytes)];
    if critical {
        parts.push(tlv(0x01, &[0xFF]));
    }
    parts.push(tlv(0x04, value));
    seq(&parts)
}

/// 清理某站点的 SSL 证书目录（删除站点时调用）。
pub fn remove_site_cert(state: &AppState, site_id: &str) {
    let dir = ssl_dir(state, site_id);
    if dir.is_dir() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_signed_cert_generation_contains_pem_blocks() {
        let hosts = vec!["myapp.test".to_string(), "localhost".to_string()];
        let (cert, key) = generate_self_signed(&hosts).unwrap();
        assert!(cert.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(cert.trim_end().ends_with("-----END CERTIFICATE-----"));
        assert!(key.starts_with("-----BEGIN PRIVATE KEY-----\n"));
        assert!(key.contains("-----END PRIVATE KEY-----"));
        let der_start = cert.find('\n').unwrap() + 1;
        let first_line = &cert[der_start..cert[der_start..].find('\n').unwrap() + der_start];
        assert!(first_line.starts_with("MI"), "DER 首行应来自 SEQUENCE 标签");
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn tlv_length_encoding_handles_long_content() {
        let long = vec![0u8; 300];
        let encoded = tlv(0x04, &long);
        assert_eq!(&encoded[..3], &[0x04, 0x82, 0x01]);
        assert_eq!(encoded.len(), 304);
    }
}
