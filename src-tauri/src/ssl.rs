//! 站点 HTTPS 证书：本地根 CA（自签名）+ 由 CA 签发的站点证书（ECDSA P-256 / SHA-256）。
//!
//! 仅依赖已有的 `ring`（无外部工具依赖）：自行拼装最小 X.509 v3 DER。
//! 根 CA 保存在 `config/ssl/ca/`（ca.cer / ca.pem / ca.key），站点证书由根 CA 签发
//! （SAN 含站点全部域名 + 127.0.0.1，有效期 397 天，到期前 30 天内自动重签）。
//! 安装根证书到受信任根存储后，浏览器访问 HTTPS 站点不再提示证书无效。

use std::path::PathBuf;

use ring::signature::KeyPair;

use crate::error::AppError;
use crate::state::AppState;

pub const CA_COMMON_NAME: &str = "PHPDevo Local CA";
const LEAF_VALID_DAYS: i64 = 397;
const CA_VALID_DAYS: i64 = 3650;
const RENEW_BEFORE_DAYS: i64 = 30;

pub struct CertPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
}

fn ssl_dir(state: &AppState, site_id: &str) -> PathBuf {
    state.paths.config.join("ssl").join(site_id)
}

fn ca_dir(state: &AppState) -> PathBuf {
    state.paths.config.join("ssl").join("ca")
}

/// 根 CA 证书（DER）路径（安装到受信任根存储时使用）。
pub fn ca_cert_path(state: &AppState) -> PathBuf {
    ca_dir(state).join("ca.cer")
}

/// 根 CA 文件是否已生成。
pub fn ca_exists(state: &AppState) -> bool {
    let d = ca_dir(state);
    d.join("ca.pem").is_file() && d.join("ca.cer").is_file() && d.join("ca.key").is_file()
}

/// 根 CA 证书的 SHA-1 指纹（40 位大写十六进制；未生成时返回 None）。
pub fn ca_thumbprint(state: &AppState) -> Option<String> {
    let der = std::fs::read(ca_cert_path(state)).ok()?;
    Some(sha1_hex(&der))
}

/// 确保根 CA 已生成并返回（证书 DER 路径，SHA-1 指纹）。
pub fn ensure_ca(state: &AppState) -> Result<(PathBuf, String), AppError> {
    let ca = load_or_create_ca(state)?;
    Ok((ca.cer_path.clone(), ca.thumbprint.clone()))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CertMeta {
    hosts: Vec<String>,
    ca: String,
    expires_at: String,
}

/// 站点证书元数据是否仍可复用：域名一致、由当前根 CA 签发、距离到期超过续签阈值。
fn cert_meta_valid(
    meta_text: &str,
    names: &[String],
    ca_thumbprint: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Ok(m) = serde_json::from_str::<CertMeta>(meta_text) else {
        return false;
    };
    if m.hosts != names {
        return false;
    }
    if !m.ca.eq_ignore_ascii_case(ca_thumbprint) {
        return false;
    }
    match chrono::DateTime::parse_from_rfc3339(&m.expires_at) {
        Ok(exp) => {
            exp.with_timezone(&chrono::Utc) > now + chrono::Duration::days(RENEW_BEFORE_DAYS)
        }
        Err(_) => false,
    }
}

/// 确保证书存在、由本地根 CA 签发且覆盖当前站点域名；域名变化、CA 变更或临近到期时自动重签。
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

    let ca = load_or_create_ca(state)?;
    let now = chrono::Utc::now();
    let meta_ok = std::fs::read_to_string(&meta)
        .ok()
        .map(|t| cert_meta_valid(&t, &names, &ca.thumbprint, now))
        .unwrap_or(false);
    if meta_ok && cert.is_file() && key.is_file() {
        return Ok(CertPaths { cert, key });
    }

    let (cert_pem, key_pem) = sign_site_cert(&ca, &names)?;
    std::fs::create_dir_all(&dir).map_err(|e| AppError::io(&dir, e))?;
    std::fs::write(&cert, cert_pem.as_bytes()).map_err(|e| AppError::io(&cert, e))?;
    std::fs::write(&key, key_pem.as_bytes()).map_err(|e| AppError::io(&key, e))?;
    let meta_value = CertMeta {
        hosts: names,
        ca: ca.thumbprint.clone(),
        expires_at: (now + chrono::Duration::days(LEAF_VALID_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    let meta_json = serde_json::to_vec_pretty(&meta_value)?;
    std::fs::write(&meta, meta_json).map_err(|e| AppError::io(&meta, e))?;
    Ok(CertPaths { cert, key })
}

/// 重新签发全部已启用 HTTPS 站点的证书（旧版自签证书 / 根 CA 变更后调用）；返回错误信息列表。
pub fn reconcile_https_sites(state: &AppState) -> Vec<String> {
    let sites: Vec<crate::sites::Site> = state.sites.read().list().to_vec();
    let mut errors = Vec::new();
    for s in sites {
        if s.https_enabled && s.kind.is_web() {
            if let Err(e) = ensure_site_cert(state, &s.id, &s.hosts) {
                errors.push(format!("HTTPS 证书（{}）：{}", s.name, e.message()));
            }
        }
    }
    errors
}

// ---------------------------------------------------------------------------
// 本地根 CA
// ---------------------------------------------------------------------------

/// 本地根 CA 的签名材料（内存态）。
pub struct LocalCa {
    /// PKCS#8 编码的 CA 私钥（DER）
    pub key_der: Vec<u8>,
    /// CA 主题名（DER Name，作为站点证书的颁发者）
    pub subject: Vec<u8>,
    /// 公钥 SHA-1（写入站点证书的 AuthorityKeyIdentifier）
    pub ski: Vec<u8>,
    /// 证书 DER 的 SHA-1 指纹（大写十六进制）
    pub thumbprint: String,
    pub cer_path: PathBuf,
    pub pem_path: PathBuf,
}

fn load_or_create_ca(state: &AppState) -> Result<LocalCa, AppError> {
    let dir = ca_dir(state);
    let pem_path = dir.join("ca.pem");
    let cer_path = dir.join("ca.cer");
    let key_path = dir.join("ca.key");
    let subject = name_cn(CA_COMMON_NAME);

    if pem_path.is_file() && cer_path.is_file() && key_path.is_file() {
        let key_der = std::fs::read(&key_path).map_err(|e| AppError::io(&key_path, e))?;
        let cer = std::fs::read(&cer_path).map_err(|e| AppError::io(&cer_path, e))?;
        let rng = ring::rand::SystemRandom::new();
        let pair = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            &key_der,
            &rng,
        )
        .map_err(|_| AppError::runtime("读取本地根证书私钥失败"))?;
        let ski = sha1(pair.public_key().as_ref());
        return Ok(LocalCa {
            thumbprint: sha1_hex(&cer),
            key_der,
            subject,
            ski,
            cer_path,
            pem_path,
        });
    }

    let (key_der, cert_der) = generate_ca_material()?;
    std::fs::create_dir_all(&dir).map_err(|e| AppError::io(&dir, e))?;
    let pem = pem_encode("CERTIFICATE", &cert_der);
    std::fs::write(&pem_path, pem.as_bytes()).map_err(|e| AppError::io(&pem_path, e))?;
    std::fs::write(&cer_path, &cert_der).map_err(|e| AppError::io(&cer_path, e))?;
    std::fs::write(&key_path, &key_der).map_err(|e| AppError::io(&key_path, e))?;

    let rng = ring::rand::SystemRandom::new();
    let pair = ring::signature::EcdsaKeyPair::from_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
        &key_der,
        &rng,
    )
    .map_err(|_| AppError::runtime("生成本地根证书失败"))?;
    let ski = sha1(pair.public_key().as_ref());
    Ok(LocalCa {
        thumbprint: sha1_hex(&cert_der),
        key_der,
        subject,
        ski,
        cer_path,
        pem_path,
    })
}

/// 生成自签名根 CA（CA:TRUE + keyCertSign/cRLSign + SubjectKeyIdentifier），返回 (私钥 DER, 证书 DER)。
fn generate_ca_material() -> Result<(Vec<u8>, Vec<u8>), AppError> {
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    const OID_EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
    const OID_PRIME256V1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
    const OID_ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
    const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13];
    const OID_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x0F];
    const OID_SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1D, 0x0E];

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| AppError::runtime("生成根证书密钥失败"))?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| AppError::runtime("加载根证书密钥失败"))?;

    let pubkey = pair.public_key().as_ref();
    let ski = sha1(pubkey);
    let spki = seq(&[
        seq(&[oid(OID_EC_PUBLIC_KEY), oid(OID_PRIME256V1)]),
        bit_string(pubkey),
    ]);
    let name = name_cn(CA_COMMON_NAME);
    let alg_sig = seq(&[oid(OID_ECDSA_SHA256)]);
    let now = chrono::Utc::now();
    let not_before = (now - chrono::Duration::days(1))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let not_after = (now + chrono::Duration::days(CA_VALID_DAYS))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let serial = random_serial();

    // BasicConstraints CA:TRUE；KeyUsage keyCertSign | cRLSign（bit5 + bit6）
    let extensions = seq(&[
        extension(OID_BASIC_CONSTRAINTS, true, &seq(&[tlv(0x01, &[0xFF])])),
        extension(OID_KEY_USAGE, true, &tlv(0x03, &[0x01, 0x06])),
        extension(OID_SUBJECT_KEY_ID, false, &tlv(0x04, &ski)),
    ]);
    let tbs = seq(&[
        tlv(0xA0, &integer(&[2])), // version v3
        integer(&serial),
        alg_sig.clone(),
        name.clone(),
        seq(&[utc_time(&not_before), utc_time(&not_after)]),
        name,
        spki,
        tlv(0xA3, &extensions),
    ]);
    let sig = pair
        .sign(&rng, &tbs)
        .map_err(|_| AppError::runtime("签发根证书失败"))?;
    let cert_der = seq(&[tbs, alg_sig, bit_string(sig.as_ref())]);
    Ok((pkcs8.as_ref().to_vec(), cert_der))
}

/// 用本地根 CA 为站点签发证书（SAN = 站点域名 + 127.0.0.1，含 SKI/AKI 链信息）。
fn sign_site_cert(ca: &LocalCa, hosts: &[String]) -> Result<(String, String), AppError> {
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    const OID_EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
    const OID_PRIME256V1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
    const OID_ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
    const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13];
    const OID_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x0F];
    const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x25];
    const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1D, 0x11];
    const OID_SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1D, 0x0E];
    const OID_AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1D, 0x23];
    const OID_SERVER_AUTH: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| AppError::runtime("生成 HTTPS 密钥失败"))?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| AppError::runtime("加载 HTTPS 密钥失败"))?;
    let ca_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca.key_der, &rng)
        .map_err(|_| AppError::runtime("加载根证书私钥失败"))?;

    let cn = hosts
        .first()
        .map(|s| s.as_str())
        .unwrap_or("localhost")
        .chars()
        .take(60)
        .collect::<String>();

    let alg_sig = seq(&[oid(OID_ECDSA_SHA256)]);
    let now = chrono::Utc::now();
    let not_before = (now - chrono::Duration::days(1))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let not_after = (now + chrono::Duration::days(LEAF_VALID_DAYS))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let serial = random_serial();

    let issuer = ca.subject.clone();
    let subject = name_cn(&cn);

    let pubkey = pair.public_key().as_ref();
    let leaf_ski = sha1(pubkey);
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

    let aki = seq(&[tlv(0x80, &ca.ski)]);
    let extensions = seq(&[
        extension(OID_BASIC_CONSTRAINTS, true, &seq(&[])),
        extension(OID_KEY_USAGE, true, &tlv(0x03, &[0x07, 0x80])),
        extension(OID_EXT_KEY_USAGE, false, &seq(&[oid(OID_SERVER_AUTH)])),
        extension(OID_SUBJECT_ALT_NAME, false, &san_value),
        extension(OID_SUBJECT_KEY_ID, false, &tlv(0x04, &leaf_ski)),
        extension(OID_AUTHORITY_KEY_ID, false, &aki),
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

    let sig = ca_pair
        .sign(&rng, &tbs)
        .map_err(|_| AppError::runtime("签发 HTTPS 证书失败"))?;
    let cert_der = seq(&[tbs, alg_sig, bit_string(sig.as_ref())]);

    let cert_pem = pem_encode("CERTIFICATE", &cert_der);
    let key_pem = pem_encode("PRIVATE KEY", pkcs8.as_ref());
    Ok((cert_pem, key_pem))
}

fn random_serial() -> Vec<u8> {
    let serial_src = uuid::Uuid::new_v4();
    let mut serial = serial_src.as_bytes().to_vec();
    serial[0] &= 0x7F;
    if serial[0] == 0 {
        serial[0] = 1;
    }
    serial
}

fn sha1(data: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data)
        .as_ref()
        .to_vec()
}

fn sha1_hex(data: &[u8]) -> String {
    sha1(data)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<String>()
}

/// 生成自签名证书与 PKCS#8 私钥（均为 PEM；保留作兼容 / 测试用途，站点证书现由根 CA 签发）。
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

    let serial = random_serial();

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
    fn ca_and_leaf_signed_certificates_generate() {
        let ca = load_or_create_test_ca();
        assert_eq!(ca.thumbprint.len(), 40);
        assert_eq!(ca.ski.len(), 20);
        let hosts = vec!["myapp.test".to_string(), "localhost".to_string()];
        let (cert, key) = sign_site_cert(&ca, &hosts).unwrap();
        assert!(cert.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(key.starts_with("-----BEGIN PRIVATE KEY-----\n"));
        // 站点证书由 CA 私钥签发：更换 CA 后同一域名得到的证书不同
        let ca2 = load_or_create_test_ca();
        let (cert2, _) = sign_site_cert(&ca2, &hosts).unwrap();
        assert_ne!(cert, cert2);
    }

    fn load_or_create_test_ca() -> LocalCa {
        let (key_der, cert_der) = generate_ca_material().unwrap();
        let rng = ring::rand::SystemRandom::new();
        let pair = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            &key_der,
            &rng,
        )
        .unwrap();
        LocalCa {
            ski: sha1(pair.public_key().as_ref()),
            thumbprint: sha1_hex(&cert_der),
            key_der,
            subject: name_cn(CA_COMMON_NAME),
            cer_path: PathBuf::new(),
            pem_path: PathBuf::new(),
        }
    }

    #[test]
    fn cert_meta_validity_rules() {
        let now = chrono::Utc::now();
        let names = vec!["a.test".to_string()];
        let meta = |hosts: &[&str], ca: &str, days: i64| {
            let exp = (now + chrono::Duration::days(days))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            serde_json::json!({
                "hosts": hosts,
                "ca": ca,
                "expires_at": exp,
            })
            .to_string()
        };
        let thumb = "AABB";
        assert!(cert_meta_valid(
            &meta(&["a.test"], thumb, 397),
            &names,
            thumb,
            now
        ));
        // 旧版 hosts 数组格式 → 不复用（升级后自动重签）
        assert!(!cert_meta_valid(r#"["a.test"]"#, &names, thumb, now));
        // 域名变化
        assert!(!cert_meta_valid(
            &meta(&["b.test"], thumb, 397),
            &names,
            thumb,
            now
        ));
        // CA 变更
        assert!(!cert_meta_valid(
            &meta(&["a.test"], "CCDD", 397),
            &names,
            thumb,
            now
        ));
        // 临近到期（30 天内）
        assert!(!cert_meta_valid(
            &meta(&["a.test"], thumb, 10),
            &names,
            thumb,
            now
        ));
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
