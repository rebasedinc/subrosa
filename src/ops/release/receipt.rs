//! OpenSSH signs the canonical SHA-256 checksum with the release signer's Ed25519 key.
//! The SSHSIG namespace binds the checksum to the repository and the build command. The archive states its version and
//! its revision, so the signed checksum covers both.

use crate::{
    digest::{Ed25519, Sha256},
    format::base64,
};

/// The public Ed25519 key registered to the release owner.
const SIGNER: &[u8; 32] = include_bytes!("signer.ed25519");

/// The SSHSIG namespace of a receipt: the repository, and the command that builds each archive.
const NAMESPACE: &[u8] = b"loadingalias/subrosa:cargo-xtask-dist-build";

/// Whether the receipt `armored` is the signature of the release key over `checksum`, the line of a `.sha256` file.
/// Checks the OpenSSH SSHSIG version 1 envelope with the fixed producer, key type, and hash algorithm.
#[must_use]
pub fn verified(armored: &[u8], checksum: &str) -> bool {
    let Some(signature) = signature(armored) else {
        return false;
    };
    let mut key = Vec::new();
    string(&mut key, b"ssh-ed25519");
    string(&mut key, SIGNER);
    let mut context = Vec::new();
    string(&mut context, NAMESPACE);
    string(&mut context, b"");
    string(&mut context, b"sha256");

    let mut envelope = b"SSHSIG\0\0\0\x01".to_vec();
    string(&mut envelope, &key);
    envelope.extend_from_slice(&context);
    // The SSH signature field contains the algorithm string and a 64-byte Ed25519 signature.
    envelope.extend_from_slice(&83_u32.to_be_bytes());
    string(&mut envelope, b"ssh-ed25519");
    envelope.extend_from_slice(&64_u32.to_be_bytes());
    let Some(raw) = signature
        .strip_prefix(envelope.as_slice())
        .and_then(|raw| raw.try_into().ok())
    else {
        return false;
    };

    let mut message = b"SSHSIG".to_vec();
    message.extend_from_slice(&context);
    string(&mut message, Sha256::of(checksum.as_bytes()).as_bytes());
    Ed25519::from_bytes(*SIGNER).verifies(&message, raw)
}

/// Appends one RFC 4251 string. Each caller supplies a fixed field or a digest.
fn string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(
        &u32::try_from(bytes.len())
            .expect("a release signature field fits u32")
            .to_be_bytes(),
    );
    out.extend_from_slice(bytes);
}

/// Decodes only a single armored SSH signature within the receipt size limit.
fn signature(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut lines = std::str::from_utf8(bytes).ok()?.lines();
    if lines.next()? != "-----BEGIN SSH SIGNATURE-----" || lines.next_back()? != "-----END SSH SIGNATURE-----" {
        return None;
    }
    base64::decode(&lines.collect::<String>())
}
