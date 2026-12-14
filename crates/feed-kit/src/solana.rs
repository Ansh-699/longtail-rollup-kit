//! The few Solana primitives the maker needs, without the full SDK:
//! base58 keys, program-derived addresses, and legacy transaction
//! compile + sign (same header, accounts and instructions as web3.js;
//! only the order of accounts within each signer/writable group may differ).

use anyhow::{anyhow, bail, Result};
use curve25519_dalek::edwards::CompressedEdwardsY;
use ed25519_dalek::{Signer as _, SigningKey};
use sha2::{Digest, Sha256};

pub type Pubkey = [u8; 32];

pub const COMPUTE_BUDGET_PROGRAM: &str = "ComputeBudget111111111111111111111111111111";

pub fn pubkey(text: &str) -> Result<Pubkey> {
    let bytes = bs58::decode(text).into_vec()?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("not a 32-byte address: {text}"))
}

pub fn b58(bytes: &[u8]) -> String {
    bs58::encode(bytes).into_string()
}

/// `findProgramAddress`: the first bump (from 255 down) whose hash is off the ed25519 curve.
pub fn find_program_address(seeds: &[&[u8]], program: &Pubkey) -> Pubkey {
    for bump in (0..=255u8).rev() {
        let mut hasher = Sha256::new();
        for seed in seeds {
            hasher.update(seed);
        }
        hasher.update([bump]);
        hasher.update(program);
        hasher.update(b"ProgramDerivedAddress");
        let hash: [u8; 32] = hasher.finalize().into();
        if CompressedEdwardsY(hash).decompress().is_none() {
            return hash;
        }
    }
    unreachable!("no viable bump for these seeds")
}

#[derive(Clone, Debug)]
pub struct AccountMeta {
    pub pubkey: Pubkey,
    pub is_signer: bool,
    pub is_writable: bool,
}

#[derive(Clone, Debug)]
pub struct Instruction {
    pub program_id: Pubkey,
    pub accounts: Vec<AccountMeta>,
    pub data: Vec<u8>,
}

pub fn set_compute_unit_limit(units: u32) -> Instruction {
    let mut data = vec![2u8];
    data.extend_from_slice(&units.to_le_bytes());
    Instruction {
        program_id: pubkey(COMPUTE_BUDGET_PROGRAM).expect("constant"),
        accounts: vec![],
        data,
    }
}

#[derive(Clone)]
pub struct Keypair {
    signing: SigningKey,
}

impl Keypair {
    /// The 64-byte JSON array written by `solana-keygen`.
    pub fn from_json(text: &str) -> Result<Self> {
        let bytes: Vec<u8> = serde_json::from_str(text.trim())?;
        let bytes: [u8; 64] = bytes
            .try_into()
            .map_err(|_| anyhow!("keypair JSON must hold 64 bytes"))?;
        let signing = SigningKey::from_keypair_bytes(&bytes)
            .map_err(|_| anyhow!("keypair bytes are inconsistent"))?;
        Ok(Self { signing })
    }

    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(seed),
        }
    }

    /// A `solana-keygen` file. On Unix the file must be readable by its
    /// owner only: a key that the group or others can read is refused.
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path)
                .map_err(|e| anyhow!("cannot read key file {}: {e}", path.display()))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                bail!(
                    "key file {} is readable by group or others (mode {:o}): chmod 600",
                    path.display(),
                    mode & 0o777
                );
            }
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow!("cannot read key file {}: {e}", path.display()))?;
        Self::from_json(&text).map_err(|e| anyhow!("key file {}: {e}", path.display()))
    }

    /// The key a service runs as. `<ROLE>_KEYPAIR_FILE` names a key file
    /// (hosted services); `<ROLE>_KEYPAIR_JSON` holds the JSON itself (tests
    /// and local runs). Setting both is an error; `None` when neither is
    /// set. A blank value counts as unset. `var` is the caller's way of
    /// reading its environment.
    pub fn for_role(role: &str, var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let read = |suffix: &str| {
            let name = format!("{role}_KEYPAIR_{suffix}");
            let value = var(&name).filter(|v| !v.trim().is_empty());
            (name, value)
        };
        let (file_name, file) = read("FILE");
        let (json_name, json) = read("JSON");
        match (file, json) {
            (Some(_), Some(_)) => bail!("set {file_name} or {json_name}, not both"),
            (Some(path), None) => Self::from_file(std::path::Path::new(path.trim()))
                .map(Some)
                .map_err(|e| anyhow!("{file_name}: {e}")),
            (None, Some(json)) => Self::from_json(&json)
                .map(Some)
                .map_err(|e| anyhow!("{json_name}: {e}")),
            (None, None) => Ok(None),
        }
    }

    pub fn pubkey(&self) -> Pubkey {
        self.signing.verifying_key().to_bytes()
    }

    /// The ed25519 signature of `message` as it is, with no prefix: what a
    /// login challenge of the private rollup's front door asks for. Never
    /// sign bytes a stranger chose without looking at them: a serialized
    /// transaction is a message too.
    pub fn sign_message(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }
}

fn short_vec(out: &mut Vec<u8>, mut len: usize) {
    loop {
        let mut byte = (len & 0x7f) as u8;
        len >>= 7;
        if len == 0 {
            out.push(byte);
            return;
        }
        byte |= 0x80;
        out.push(byte);
    }
}

/// Legacy message: writable signers (fee payer first), readonly signers,
/// writable non-signers, readonly non-signers -- each in first-seen order.
pub fn compile_message(
    payer: &Pubkey,
    instructions: &[Instruction],
    blockhash: &[u8; 32],
) -> Result<Vec<u8>> {
    let mut keys: Vec<(Pubkey, bool, bool)> = vec![(*payer, true, true)];
    let mut upsert = |key: Pubkey, signer: bool, writable: bool| {
        if let Some(entry) = keys.iter_mut().find(|entry| entry.0 == key) {
            entry.1 |= signer;
            entry.2 |= writable;
        } else {
            keys.push((key, signer, writable));
        }
    };
    for ix in instructions {
        for meta in &ix.accounts {
            upsert(meta.pubkey, meta.is_signer, meta.is_writable);
        }
        upsert(ix.program_id, false, false);
    }
    let group = |signer: bool, writable: bool| {
        keys.iter()
            .filter(move |k| k.1 == signer && k.2 == writable)
    };
    let ordered: Vec<_> = group(true, true)
        .chain(group(true, false))
        .chain(group(false, true))
        .chain(group(false, false))
        .copied()
        .collect();
    if ordered.len() > 256 {
        bail!("too many accounts");
    }
    let index = |key: &Pubkey| {
        ordered
            .iter()
            .position(|k| k.0 == *key)
            .expect("every key was collected") as u8
    };

    let mut out = vec![
        ordered.iter().filter(|k| k.1).count() as u8,
        ordered.iter().filter(|k| k.1 && !k.2).count() as u8,
        ordered.iter().filter(|k| !k.1 && !k.2).count() as u8,
    ];
    short_vec(&mut out, ordered.len());
    for key in &ordered {
        out.extend_from_slice(&key.0);
    }
    out.extend_from_slice(blockhash);
    short_vec(&mut out, instructions.len());
    for ix in instructions {
        out.push(index(&ix.program_id));
        short_vec(&mut out, ix.accounts.len());
        for meta in &ix.accounts {
            out.push(index(&meta.pubkey));
        }
        short_vec(&mut out, ix.data.len());
        out.extend_from_slice(&ix.data);
    }
    Ok(out)
}

/// A single-signer wire transaction and its signature (the transaction id).
pub fn sign_transaction(
    payer: &Keypair,
    instructions: &[Instruction],
    blockhash: &[u8; 32],
) -> Result<(Vec<u8>, [u8; 64])> {
    let message = compile_message(&payer.pubkey(), instructions, blockhash)?;
    let signature = payer.signing.sign(&message).to_bytes();
    let mut wire = Vec::with_capacity(1 + 64 + message.len());
    short_vec(&mut wire, 1);
    wire.extend_from_slice(&signature);
    wire.extend_from_slice(&message);
    if wire.len() > 1232 {
        bail!(
            "transaction is {} bytes, over the 1232-byte packet limit",
            wire.len()
        );
    }
    Ok((wire, signature))
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// RFC 8032, section 7.1, test 2: a one-byte message.
    #[test]
    fn a_message_is_signed_as_rfc_8032_says() {
        let seed: [u8; 32] =
            hex("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
                .try_into()
                .unwrap();
        let key = Keypair::from_seed(&seed);
        assert_eq!(
            key.pubkey().to_vec(),
            hex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c")
        );
        let signature = key.sign_message(&[0x72]);
        assert_eq!(
            signature.to_vec(),
            hex(concat!(
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da",
                "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
            ))
        );
        // It verifies for this message and this key only.
        let public = VerifyingKey::from_bytes(&key.pubkey()).unwrap();
        let signature = Signature::from_bytes(&signature);
        assert!(public.verify(&[0x72], &signature).is_ok());
        assert!(public.verify(&[0x73], &signature).is_err());
        let other = VerifyingKey::from_bytes(&Keypair::from_seed(&[1; 32]).pubkey()).unwrap();
        assert!(other.verify(&[0x72], &signature).is_err());
    }

    fn key_json(seed: u8) -> String {
        let bytes = SigningKey::from_bytes(&[seed; 32]).to_keypair_bytes();
        serde_json::to_string(&bytes.to_vec()).unwrap()
    }

    #[cfg(unix)]
    fn key_file(name: &str, seed: u8, mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path =
            std::env::temp_dir().join(format!("feed-kit-{}-{name}.json", std::process::id()));
        std::fs::write(&path, key_json(seed)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn a_role_reads_its_key_from_one_variable_only() {
        let json = key_json(7);
        let expected = Keypair::from_seed(&[7; 32]).pubkey();
        let only_json = |name: &str| (name == "REPORTER_KEYPAIR_JSON").then(|| json.clone());
        assert_eq!(
            Keypair::for_role("REPORTER", only_json)
                .unwrap()
                .unwrap()
                .pubkey(),
            expected
        );
        // Another role sees nothing, and a blank value counts as unset.
        assert!(Keypair::for_role("KEEPER", only_json).unwrap().is_none());
        assert!(Keypair::for_role("REPORTER", |_| Some("  ".into()))
            .unwrap()
            .is_none());
        // Both set is refused, naming the two variables.
        let error = Keypair::for_role("REPORTER", |_| Some(json.clone()))
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("REPORTER_KEYPAIR_FILE") && error.contains("REPORTER_KEYPAIR_JSON"),
            "{error}"
        );
        // A bad value names its variable and never echoes the value.
        let error = Keypair::for_role("REPORTER", |name| {
            name.ends_with("_JSON").then(|| "[1,2,3]".to_string())
        })
        .err()
        .unwrap()
        .to_string();
        assert!(
            error.starts_with("REPORTER_KEYPAIR_JSON:") && !error.contains("[1,2,3]"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_key_file_must_be_private_to_its_owner() {
        let private = key_file("private", 8, 0o600);
        let path = private.to_str().unwrap().to_string();
        let from_file = |name: &str| (name == "KEEPER_KEYPAIR_FILE").then(|| path.clone());
        assert_eq!(
            Keypair::for_role("KEEPER", from_file)
                .unwrap()
                .unwrap()
                .pubkey(),
            Keypair::from_seed(&[8; 32]).pubkey()
        );
        for mode in [0o640, 0o604, 0o644] {
            let shared = key_file("shared", 8, mode);
            let error = Keypair::from_file(&shared).err().unwrap().to_string();
            assert!(
                error.contains("readable by group or others"),
                "{mode:o}: {error}"
            );
            std::fs::remove_file(shared).unwrap();
        }
        std::fs::remove_file(&private).unwrap();
        // A missing file is an error that names the variable.
        let error = Keypair::for_role("KEEPER", from_file)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.starts_with("KEEPER_KEYPAIR_FILE: cannot read key file"),
            "{error}"
        );
    }

    #[test]
    fn a_cloned_key_is_the_same_key() {
        let key = Keypair::from_seed(&[9; 32]);
        let copy = key.clone();
        assert_eq!(copy.pubkey(), key.pubkey());
        let challenge = b"sign in to the rollup: 5f2c";
        assert_eq!(copy.sign_message(challenge), key.sign_message(challenge));
        // And it signs the same transaction.
        let transfer = Instruction {
            program_id: [0; 32],
            accounts: vec![AccountMeta {
                pubkey: key.pubkey(),
                is_signer: true,
                is_writable: true,
            }],
            data: vec![2, 0, 0, 0],
        };
        let transfer = [transfer];
        let ours = sign_transaction(&key, &transfer, &[5; 32]).unwrap();
        assert_eq!(sign_transaction(&copy, &transfer, &[5; 32]).unwrap(), ours);
        // A transaction's signature is the signature of its message.
        let message = &ours.0[65..];
        assert_eq!(key.sign_message(message), ours.1);
    }
}
