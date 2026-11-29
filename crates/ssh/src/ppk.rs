//! PuTTY 私钥（.ppk）解析。
//!
//! PuTTY 的 PPK 是自有格式，`russh` 只认 OpenSSH/PEM。这里按 PuTTY 手册附录 C
//! 实现 v2 / v3 的解密与校验，再把私钥重新编码成 OpenSSH 私钥（`openssh-key-v1`），
//! 交给既有的 `decode_secret_key` 解析，避免在认证链路里引入第二套私钥类型。
//!
//! 支持的算法：`ssh-rsa`、`ssh-ed25519`、`ecdsa-sha2-nistp256/384/521`。
//! `ssh-dss` 属淘汰算法，直接给出明确错误。

use aes::Aes256;
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::Sha256;

const HEADER_PREFIX: &str = "PuTTY-User-Key-File-";
const MAC_KEY_LABEL: &[u8] = b"putty-private-key-file-mac-key";

type Aes256CbcDec = cbc::Decryptor<Aes256>;

/// 文本是否看起来像 PPK 私钥（文件或粘贴内容都走这里先做分流）。
pub(crate) fn looks_like_ppk(content: &str) -> bool {
    content
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with(HEADER_PREFIX)
}

/// 把 PPK 内容转换成 OpenSSH 私钥 PEM 文本。
pub(crate) fn convert_to_openssh(content: &str, passphrase: Option<&str>) -> Result<String> {
    let file = parse(content)?;
    let (private_plaintext, mac_key) = decrypt_private_blob(&file, passphrase)?;
    verify_mac(&file, &private_plaintext, &mac_key)?;
    let (public_blob, private_blob) = encode_private_blob(&file, &private_plaintext)?;
    Ok(encode_openssh_pem(&public_blob, &private_blob))
}

/// 从 PPK 内容里取出可采用于 `authorized_keys` 的公钥行（`<算法> <base64> <注释>`）。
#[allow(dead_code)] // 供「导出公钥」入口使用（issue #558 后续 UI）
pub(crate) fn public_key_line(content: &str) -> Result<String> {
    let file = parse(content)?;
    Ok(format!(
        "{} {} {}",
        file.algorithm,
        BASE64.encode(&file.public_blob),
        file.comment
    ))
}

struct PpkFile {
    version: u32,
    algorithm: String,
    encryption: String,
    comment: String,
    public_blob: Vec<u8>,
    private_blob: Vec<u8>,
    mac: Vec<u8>,
    argon2: Option<Argon2Params>,
}

struct Argon2Params {
    memory_kib: u32,
    passes: u32,
    parallelism: u32,
    salt: Vec<u8>,
}

fn parse(content: &str) -> Result<PpkFile> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized.lines().skip_while(|line| line.trim().is_empty());

    let header = lines.next().context("PPK 文件为空")?;
    let (version, algorithm) = header
        .strip_prefix(HEADER_PREFIX)
        .with_context(|| format!("不是 PuTTY 私钥文件：{header}"))?
        .split_once(':')
        .context("PPK 头部缺少算法")?;
    let version: u32 = version.trim().parse().context("PPK 版本号无法解析")?;
    if !(2..=3).contains(&version) {
        bail!("暂不支持 PPK v{version}，请用 PuTTYgen 另存为 v2/v3");
    }
    let algorithm = algorithm.trim().to_string();

    let mut encryption = None;
    let mut comment = String::new();
    let mut public_lines = None;
    for line in lines.by_ref() {
        if let Some(value) = line.strip_prefix("Encryption: ") {
            encryption = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("Comment: ") {
            comment = value.to_string();
        } else if let Some(value) = line.strip_prefix("Public-Lines: ") {
            public_lines = Some(value.trim().parse::<usize>().context("Public-Lines 非法")?);
            break;
        }
    }
    let encryption = encryption.unwrap_or_else(|| "none".to_string());
    let public_blob = read_base64_block(&mut lines, public_lines.context("缺少公钥段")?)?;

    let mut argon2 = None;
    let mut private_lines = None;
    for line in lines.by_ref() {
        if let Some(value) = line.strip_prefix("Private-Lines: ") {
            private_lines = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .context("Private-Lines 非法")?,
            );
            break;
        }
        argon2 = parse_argon2_header(argon2, line)?;
    }
    let private_blob = read_base64_block(&mut lines, private_lines.context("缺少私钥段")?)?;

    let mac_line = lines
        .find(|line| line.starts_with("Private-MAC: "))
        .context("缺少 Private-MAC 段")?;
    let mac = hex::decode(mac_line.trim_start_matches("Private-MAC: ").trim())
        .context("Private-MAC 不是合法十六进制")?;

    if encryption != "none" && encryption != "aes256-cbc" {
        bail!("暂不支持 PPK 的加密算法 {encryption}");
    }
    if encryption == "aes256-cbc" && argon2.is_none() && version >= 3 {
        bail!("PPK v3 缺少 Argon2 参数");
    }

    Ok(PpkFile {
        version,
        algorithm,
        encryption,
        comment,
        public_blob,
        private_blob,
        mac,
        argon2,
    })
}

fn parse_argon2_header(current: Option<Argon2Params>, line: &str) -> Result<Option<Argon2Params>> {
    let mut params = current.unwrap_or(Argon2Params {
        memory_kib: 0,
        passes: 0,
        parallelism: 0,
        salt: Vec::new(),
    });
    if let Some(value) = line.strip_prefix("Key-Derivation: ") {
        if !value.trim().starts_with("Argon2") {
            bail!("暂不支持 PPK 的密钥派生方式 {value}");
        }
    } else if let Some(value) = line.strip_prefix("Argon2-Memory: ") {
        params.memory_kib = value.trim().parse().context("Argon2-Memory 非法")?;
    } else if let Some(value) = line.strip_prefix("Argon2-Passes: ") {
        params.passes = value.trim().parse().context("Argon2-Passes 非法")?;
    } else if let Some(value) = line.strip_prefix("Argon2-Parallelism: ") {
        params.parallelism = value.trim().parse().context("Argon2-Parallelism 非法")?;
    } else if let Some(value) = line.strip_prefix("Argon2-Salt: ") {
        params.salt = hex::decode(value.trim()).context("Argon2-Salt 不是合法十六进制")?;
    } else if line.starts_with("Private-Lines") || line.is_empty() {
        return Ok(Some(params));
    } else {
        // 未知头字段：保持兼容，忽略。
    }
    Ok(Some(params))
}

fn read_base64_block<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    count: usize,
) -> Result<Vec<u8>> {
    let mut encoded = String::new();
    for _ in 0..count {
        let line = lines.next().context("PPK 段行数不足")?;
        encoded.push_str(line.trim());
    }
    BASE64.decode(encoded).context("PPK base64 解码失败")
}

fn decrypt_private_blob(file: &PpkFile, passphrase: Option<&str>) -> Result<(Vec<u8>, Vec<u8>)> {
    match file.encryption.as_str() {
        "none" => Ok((file.private_blob.clone(), Vec::new())),
        "aes256-cbc" => {
            let passphrase = passphrase
                .filter(|value| !value.is_empty())
                .context("这个 PPK 私钥设置了密码，请输入密码")?;
            let (key, iv, mac_key) = derive_keys(file, passphrase)?;
            let mut buffer = file.private_blob.clone();
            if buffer.is_empty() || buffer.len() % 16 != 0 {
                bail!("PPK 私钥段长度不是 16 的倍数");
            }
            let mut decryptor = Aes256CbcDec::new_from_slices(&key, &iv)
                .map_err(|error| anyhow::anyhow!("AES 初始化失败：{error}"))?;
            for chunk in buffer.chunks_mut(16) {
                decryptor.decrypt_block_mut(chunk.into());
            }
            Ok((buffer, mac_key))
        }
        other => bail!("暂不支持 PPK 的加密算法 {other}"),
    }
}

fn derive_keys(file: &PpkFile, passphrase: &str) -> Result<([u8; 32], [u8; 16], Vec<u8>)> {
    if file.version >= 3 {
        use argon2::{Algorithm, Argon2, Params, Version};
        let params = file.argon2.as_ref().context("PPK v3 缺少 Argon2 参数")?;
        let argon2_params = Params::new(
            params.memory_kib,
            params.passes,
            params.parallelism,
            Some(80),
        )
        .map_err(|error| anyhow::anyhow!("Argon2 参数非法：{error}"))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params);
        let mut output = [0u8; 80];
        argon2
            .hash_password_into(passphrase.as_bytes(), &params.salt, &mut output)
            .map_err(|error| anyhow::anyhow!("Argon2 派生失败：{error}"))?;
        let key: [u8; 32] = output[0..32].try_into().expect("32 字节");
        let iv: [u8; 16] = output[32..48].try_into().expect("16 字节");
        let mac_key = output[48..80].to_vec();
        Ok((key, iv, mac_key))
    } else {
        use sha1::{Digest, Sha1 as Sha1Digest};
        let mut key = Vec::with_capacity(32);
        for sequence in 0u32..2 {
            let mut hasher = Sha1Digest::new();
            hasher.update(sequence.to_be_bytes());
            hasher.update(passphrase.as_bytes());
            key.extend_from_slice(&hasher.finalize());
        }
        key.truncate(32);
        let mut mac_hasher = Sha1Digest::new();
        mac_hasher.update(MAC_KEY_LABEL);
        mac_hasher.update(passphrase.as_bytes());
        let mac_key = mac_hasher.finalize().to_vec();
        Ok((key.try_into().expect("32 字节"), [0u8; 16], mac_key))
    }
}

fn verify_mac(file: &PpkFile, private_plaintext: &[u8], mac_key: &[u8]) -> Result<()> {
    let mut preimage = Vec::new();
    push_ssh_string(&mut preimage, file.algorithm.as_bytes());
    push_ssh_string(&mut preimage, file.encryption.as_bytes());
    push_ssh_string(&mut preimage, file.comment.as_bytes());
    push_ssh_string(&mut preimage, &file.public_blob);
    push_ssh_string(&mut preimage, private_plaintext);

    let matches = if file.version >= 3 {
        let mut mac = Hmac::<Sha256>::new_from_slice(mac_key)
            .map_err(|error| anyhow::anyhow!("MAC 密钥非法：{error}"))?;
        mac.update(&preimage);
        mac.verify_slice(&file.mac).is_ok()
    } else {
        let mut mac = Hmac::<Sha1>::new_from_slice(mac_key)
            .map_err(|error| anyhow::anyhow!("MAC 密钥非法：{error}"))?;
        mac.update(&preimage);
        mac.verify_slice(&file.mac).is_ok()
    };
    if !matches {
        bail!("PPK 校验失败：密码不正确，或文件已被修改");
    }
    Ok(())
}

fn push_ssh_string(buffer: &mut Vec<u8>, value: &[u8]) {
    buffer.extend_from_slice(&(value.len() as u32).to_be_bytes());
    buffer.extend_from_slice(value);
}

fn encode_private_blob(file: &PpkFile, plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut public = FieldReader {
        bytes: &file.public_blob,
    };
    let mut private = FieldReader { bytes: plaintext };
    let algorithm_field = public.field()?;
    let algorithm = std::str::from_utf8(&algorithm_field[4..]).context("算法名不是 UTF-8")?;
    if algorithm != file.algorithm {
        bail!("PPK 公钥算法与头部不一致");
    }

    let mut blob = Vec::new();
    // checkint ×2：OpenSSH 用它们校验解密是否正确；这里取固定值即可。
    blob.extend_from_slice(&0xdead_beefu32.to_be_bytes());
    blob.extend_from_slice(&0xdead_beefu32.to_be_bytes());
    blob.extend_from_slice(&algorithm_field);

    let mut canonical_public = Vec::new();
    push_ssh_string(&mut canonical_public, algorithm.as_bytes());
    match algorithm {
        "ssh-rsa" => {
            let exponent = public.field()?;
            let modulus = public.field()?;
            let exponent = normalize_mpint(&exponent);
            let modulus = normalize_mpint(&modulus);
            canonical_public.extend_from_slice(&exponent);
            canonical_public.extend_from_slice(&modulus);
            let d = normalize_mpint(&private.field()?);
            let p = normalize_mpint(&private.field()?);
            let q = normalize_mpint(&private.field()?);
            let iqmp = normalize_mpint(&private.field()?);
            for field in [&modulus, &exponent, &d, &iqmp, &p, &q] {
                blob.extend_from_slice(field);
            }
        }
        "ssh-ed25519" => {
            let public_key = public.field()?;
            // PPK 把 Ed25519 私钥存成整数，需还原成 32 字节定长种子。
            let seed = normalize_ed25519_seed(&mpint_bytes(&private.field()?));
            let public_raw = &public_key[4..];
            let mut private_raw = seed;
            private_raw.extend_from_slice(public_raw);
            push_ssh_string(&mut blob, public_raw);
            push_ssh_string(&mut blob, &private_raw);
            canonical_public = file.public_blob.clone();
        }
        algorithm if algorithm.starts_with("ecdsa-sha2-") => {
            let curve = public.field()?;
            let point = public.field()?;
            let d = normalize_mpint(&private.field()?);
            blob.extend_from_slice(&curve);
            blob.extend_from_slice(&point);
            blob.extend_from_slice(&d);
            canonical_public = file.public_blob.clone();
        }
        other => bail!("暂不支持 PPK 里的 {other} 私钥（请用 PuTTYgen 转成 OpenSSH 格式）"),
    }
    push_ssh_string(&mut blob, file.comment.as_bytes());
    // OpenSSH 要求私钥块按 1,2,3… 填充到块大小倍数。
    let mut padding = 1u8;
    while blob.len() % 8 != 0 {
        blob.push(padding);
        padding = padding.wrapping_add(1);
    }
    Ok((canonical_public, blob))
}

/// 把 mpint 字段整理成 SSH 规范形式：去掉多余前导 0，最高位为 1 时补符号字节。
fn normalize_mpint(field: &[u8]) -> Vec<u8> {
    let (prefix, content) = field.split_at(4);
    let mut value = content;
    while value.len() > 1 && value[0] == 0 && value[1] & 0x80 == 0 {
        value = &value[1..];
    }
    let mut out = Vec::with_capacity(value.len() + 5);
    let needs_sign = value.first().is_some_and(|byte| byte & 0x80 != 0);
    let length = (value.len() + usize::from(needs_sign)) as u32;
    out.extend_from_slice(&length.to_be_bytes());
    if needs_sign {
        out.push(0);
    }
    out.extend_from_slice(value);
    let _ = prefix;
    out
}

fn normalize_ed25519_seed(bytes: &[u8]) -> Vec<u8> {
    let mut seed = bytes.to_vec();
    if seed.len() == 33 && seed[0] == 0 {
        seed.remove(0);
    }
    if seed.len() > 32 {
        seed = seed[seed.len() - 32..].to_vec();
    }
    let mut padded = vec![0u8; 32 - seed.len()];
    padded.extend_from_slice(&seed);
    padded
}

fn mpint_bytes(field: &[u8]) -> Vec<u8> {
    // field 是「长度前缀 + mpint 内容」，去掉长度前缀后返回内容。
    let mut reader = plaintext_reader(field);
    reader.string().unwrap_or_default()
}

fn plaintext_reader(bytes: &[u8]) -> FieldReader<'_> {
    FieldReader { bytes }
}

struct FieldReader<'a> {
    bytes: &'a [u8],
}

impl<'a> FieldReader<'a> {
    fn string(&mut self) -> Result<Vec<u8>> {
        let field = self.field()?;
        Ok(field[4..].to_vec())
    }

    fn field(&mut self) -> Result<Vec<u8>> {
        if self.bytes.len() < 4 {
            bail!("PPK 字段长度不足");
        }
        let length = u32::from_be_bytes(self.bytes[0..4].try_into().expect("4 字节")) as usize;
        let total = 4 + length;
        if self.bytes.len() < total {
            bail!("PPK 字段长度越界");
        }
        let field = self.bytes[0..total].to_vec();
        self.bytes = &self.bytes[total..];
        Ok(field)
    }
}

fn encode_openssh_pem(public_blob: &[u8], private_blob: &[u8]) -> String {
    let mut blob = Vec::new();
    blob.extend_from_slice(b"openssh-key-v1\0");
    push_ssh_string(&mut blob, b"none");
    push_ssh_string(&mut blob, b"none");
    push_ssh_string(&mut blob, b"");
    blob.extend_from_slice(&1u32.to_be_bytes());
    push_ssh_string(&mut blob, public_blob);
    push_ssh_string(&mut blob, private_blob);

    let encoded = BASE64.encode(&blob);
    let mut pem = String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n");
    for chunk in encoded.as_bytes().chunks(70) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 是 ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END OPENSSH PRIVATE KEY-----\n");
    pem
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试样本由独立实现（Python cryptography + argon2）按 PuTTY 手册附录 C 生成，
    /// 覆盖 v2/v3、明文/加密、RSA/Ed25519/ECDSA 三种算法。
    const ED25519_V3_PLAIN: &str = include_str!("ppk_fixtures/ed25519_v3_plain.ppk");
    const ED25519_V3_AES: &str = include_str!("ppk_fixtures/ed25519_v3_aes.ppk");
    const RSA_V2_PLAIN: &str = include_str!("ppk_fixtures/rsa_v2_plain.ppk");
    const RSA_V2_AES: &str = include_str!("ppk_fixtures/rsa_v2_aes.ppk");
    const ECDSA_V2_AES: &str = include_str!("ppk_fixtures/ecdsa_v2_aes.ppk");
    const DSA_V2_PLAIN: &str = include_str!("ppk_fixtures/dsa_v2_plain.ppk");

    fn decode(pem: &str) -> russh::keys::PrivateKey {
        russh::keys::decode_secret_key(pem, None).expect("转换后的 OpenSSH 私钥应能被 russh 解析")
    }

    #[test]
    fn recognizes_ppk_content() {
        assert!(looks_like_ppk(ED25519_V3_PLAIN));
        assert!(looks_like_ppk(
            "\u{feff}\r\nPuTTY-User-Key-File-2: ssh-rsa\r\n"
        ));
        assert!(!looks_like_ppk("-----BEGIN OPENSSH PRIVATE KEY-----"));
    }

    #[test]
    fn converts_plain_ed25519_v3() {
        let pem = convert_to_openssh(ED25519_V3_PLAIN, None).expect("转换应成功");
        let key = decode(&pem);
        assert_eq!(key.algorithm(), russh::keys::Algorithm::Ed25519);
        let public = public_key_line(ED25519_V3_PLAIN).expect("导出公钥");
        assert!(public.starts_with("ssh-ed25519 AAAA"));
        assert!(public.ends_with("navop-ed25519-plain"));
    }

    #[test]
    fn converts_encrypted_ed25519_v3_with_argon2() {
        let pem = convert_to_openssh(ED25519_V3_AES, Some("correct horse")).expect("转换应成功");
        decode(&pem);
        assert!(public_key_line(ED25519_V3_AES).is_ok());
    }

    #[test]
    fn converts_plain_rsa_v2() {
        let pem = convert_to_openssh(RSA_V2_PLAIN, None).expect("转换应成功");
        decode(&pem);
    }

    #[test]
    fn converts_encrypted_rsa_v2() {
        let pem = convert_to_openssh(RSA_V2_AES, Some("hunter2")).expect("转换应成功");
        decode(&pem);
    }

    #[test]
    fn converts_encrypted_ecdsa_v2() {
        let pem = convert_to_openssh(ECDSA_V2_AES, Some("secret")).expect("转换应成功");
        decode(&pem);
    }

    #[test]
    fn reports_missing_or_wrong_passphrase() {
        let missing = convert_to_openssh(RSA_V2_AES, None).expect_err("缺密码应失败");
        assert!(missing.to_string().contains("请输入密码"), "{missing}");

        let wrong = convert_to_openssh(RSA_V2_AES, Some("wrong")).expect_err("错密码应失败");
        assert!(wrong.to_string().contains("密码不正确"), "{wrong}");
    }

    #[test]
    fn rejects_unsupported_dsa_key() {
        let error = convert_to_openssh(DSA_V2_PLAIN, None).expect_err("DSA 应给出明确错误");
        let message = error.to_string();
        assert!(message.contains("ssh-dss"), "{message}");
    }
}
