//! Encryption of stored secrets. The key is a file next to the database, so a
//! copy of the database alone gives nothing away.

use std::io::Write as _;
use std::path::Path;

use anyhow::{bail, Context as _};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};

const KEY_BYTES: usize = 32;

fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random source: {e}"))?;
    Ok(b)
}

pub struct Keyring(LessSafeKey);

impl Keyring {
    /// A key that lives only in memory.
    pub fn ephemeral() -> anyhow::Result<Self> {
        Self::from_bytes(&random::<KEY_BYTES>()?)
    }

    /// The key in `path`, created on first use.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            create(path).with_context(|| format!("Creating {}", path.display()))?;
        }
        let bytes = std::fs::read(path).with_context(|| format!("Reading {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Self::from_bytes(&bytes).with_context(|| format!("Key file {}", path.display()))
    }

    fn from_bytes(bytes: &[u8]) -> anyhow::Result<Self> {
        match UnboundKey::new(&AES_256_GCM, bytes) {
            Ok(k) => Ok(Keyring(LessSafeKey::new(k))),
            Err(_) => bail!("not a {KEY_BYTES} byte key"),
        }
    }

    /// `name` is bound into the result, so one secret cannot stand in for another.
    pub fn seal(&self, name: &str, secret: &str) -> anyhow::Result<Vec<u8>> {
        let nonce = random::<NONCE_LEN>()?;
        let mut body = secret.as_bytes().to_vec();
        self.0
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(name.as_bytes()), &mut body)
            .map_err(|_| anyhow::anyhow!("encryption failed"))?;
        Ok([nonce.as_slice(), &body].concat())
    }

    /// `None` when the value was sealed with another key or changed since.
    pub fn open_sealed(&self, name: &str, sealed: &[u8]) -> Option<String> {
        let (nonce, body) = sealed.split_at_checked(NONCE_LEN)?;
        let mut body = body.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let plain = self.0.open_in_place(nonce, Aad::from(name.as_bytes()), &mut body).ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }
}

/// Written under a temporary name and linked into place, so a second process
/// starting at the same moment reads a whole key and never replaces it.
fn create(path: &Path) -> anyhow::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    f.write_all(&random::<KEY_BYTES>()?)?;
    f.sync_all()?;
    let linked = std::fs::hard_link(&tmp, path);
    std::fs::remove_file(&tmp)?;
    match linked {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_need_the_same_key_and_name() {
        let path = std::env::temp_dir().join(format!("pathless-web-key-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let key = Keyring::open(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let sealed = key.seal("a", "hush").unwrap();
        assert!(!sealed.windows(4).any(|w| w == b"hush"));
        assert_ne!(sealed, key.seal("a", "hush").unwrap());
        let again = Keyring::open(&path).unwrap();
        assert_eq!(again.open_sealed("a", &sealed).as_deref(), Some("hush"));
        assert_eq!(again.open_sealed("b", &sealed), None);
        assert_eq!(again.open_sealed("a", &sealed[..5]), None);
        assert_eq!(Keyring::ephemeral().unwrap().open_sealed("a", &sealed), None);
        std::fs::write(&path, b"short").unwrap();
        assert!(Keyring::open(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }
}
