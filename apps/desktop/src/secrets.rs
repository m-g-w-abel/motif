//! Android has no OS keyring for `keyring`, so this makes `Secrets.kt`
//! its store: secrets encrypted with a key held in the Android Keystore.
//! [`integrations::settings::Secrets`] then uses it as on the desktop.

use keyring::credential::{Credential, CredentialApi, CredentialBuilderApi};

/// Makes the Android Keystore the default store.
pub fn init() {
    keyring::set_default_credential_builder(Box::new(Keystore));
}

struct Keystore;

impl CredentialBuilderApi for Keystore {
    fn build(
        &self,
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> keyring::Result<Box<Credential>> {
        Ok(Box::new(Secret {
            key: format!("{service}/{user}"),
        }))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Not plugin calls: those hang once the activity is gone (a swiped-away app, still scrobbling).
struct Secret {
    key: String,
}

fn failed(err: android_jni::Error) -> keyring::Error {
    keyring::Error::PlatformFailure(err.into())
}

impl CredentialApi for Secret {
    fn set_secret(&self, secret: &[u8]) -> keyring::Result<()> {
        let secret = std::str::from_utf8(secret)
            .map_err(|_| keyring::Error::BadEncoding(secret.to_vec()))?;
        android_jni::set_secret(&self.key, Some(secret)).map_err(failed)
    }

    fn get_secret(&self) -> keyring::Result<Vec<u8>> {
        match android_jni::secret(&self.key).map_err(failed)? {
            Some(secret) => Ok(secret.into()),
            None => Err(keyring::Error::NoEntry),
        }
    }

    fn delete_credential(&self) -> keyring::Result<()> {
        android_jni::set_secret(&self.key, None).map_err(failed)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
