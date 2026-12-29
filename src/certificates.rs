//! The certificate files of a connection. Their paths are options of the URL, under the names that the programs of
//! each server use.

use std::fs;

use anyhow::{Context as _, Result, bail};
use native_tls::{Certificate, Identity, TlsConnectorBuilder};

use crate::{connection_url::ConnectionUrl, db::Engine};

pub struct CertificateOption {
    pub name: &'static str,
    pub label: &'static str,
}

/// The first one names who may sign the certificate of the server.
///
/// shortcut: the other engines trust only what macOS trusts, upgrade when someone runs one with an authority of
/// their own.
pub fn options(engine: Engine) -> &'static [CertificateOption] {
    match engine {
        Engine::Postgres => &[
            CertificateOption { name: "sslrootcert", label: phrase!("Authority certificate") },
            CertificateOption { name: "sslcert", label: phrase!("Client certificate") },
            CertificateOption { name: "sslkey", label: phrase!("Client key") },
        ],
        Engine::MySql => &[
            CertificateOption { name: "ssl-ca", label: phrase!("Authority certificate") },
            CertificateOption { name: "sslidentity", label: phrase!("Client certificate and key, as .p12") },
        ],
        Engine::MongoDb => &[
            CertificateOption { name: "tlsCAFile", label: phrase!("Authority certificate") },
            CertificateOption { name: "tlsCertificateKeyFile", label: phrase!("Client certificate and key") },
        ],
        _ => &[],
    }
}

/// Who else than macOS may sign the certificate of the server. Empty for nobody.
pub fn authority(url: &ConnectionUrl) -> &str {
    let Some(option) = options(url.product.engine()).first() else { return "" };
    let found = url.other_options.iter().find(|(name, _)| name.eq_ignore_ascii_case(option.name));
    found.map_or("", |(_, path)| path)
}

/// The three files of PostgreSQL.
#[derive(Default)]
pub struct Files {
    authority: Option<String>,
    certificate: Option<String>,
    key: Option<String>,
}

impl Files {
    /// Whether the option was the path of a file, and is kept here now.
    pub fn take(&mut self, name: &str, path: &str) -> bool {
        let file = match name.to_ascii_lowercase().as_str() {
            "sslrootcert" => &mut self.authority,
            "sslcert" => &mut self.certificate,
            "sslkey" => &mut self.key,
            _ => return false,
        };
        // "system" is what macOS trusts, as without the option.
        *file = Some(path.to_owned()).filter(|path| !path.is_empty() && path != "system");
        true
    }

    pub fn add_to(&self, tls: &mut TlsConnectorBuilder) -> Result<()> {
        if let Some(path) = &self.authority {
            let certificates = Certificate::stack_from_pem(&read(path)?);
            let certificates = certificates.with_context(|| said!("%{path} is not a certificate", path))?;
            for certificate in certificates {
                tls.add_root_certificate(certificate);
            }
        }
        match (&self.certificate, &self.key) {
            (Some(certificate), Some(key)) => {
                tls.identity(read_identity(certificate, key)?);
            }
            (Some(_), None) => bail!(said!("The client certificate needs its key")),
            (None, Some(_)) => bail!(said!("The client key needs its certificate")),
            (None, None) => {}
        }
        Ok(())
    }
}

fn read_identity(certificate_path: &str, key_path: &str) -> Result<Identity> {
    let (certificate, key) = (read(certificate_path)?, read(key_path)?);
    // macOS only takes this format, and other programs write several.
    let key = key.trim_ascii_start();
    if !key.starts_with(b"-----BEGIN PRIVATE KEY-----") {
        bail!(said!(
            "The client key has a format that macOS does not read, or a password. This makes a copy that works: \
             openssl pkcs8 -topk8 -nocrypt -in %{key_path} -out client-key-pkcs8.pem",
            key_path
        ));
    }
    let identity = Identity::from_pkcs8(&certificate, key);
    identity.with_context(|| {
        said!("%{certificate_path} and %{key_path} do not belong together", certificate_path, key_path)
    })
}

fn read(path: &str) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| said!("Could not read %{path}", path))
}
