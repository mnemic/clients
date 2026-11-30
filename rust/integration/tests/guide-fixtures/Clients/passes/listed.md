# A listed page

The page runs on the database the README made.

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    let names = shop
        .execute("FROM [Fixture].[Things] ORDER BY [Id] SELECT [Name]")
        .await?;
    for row in names.rows() {
        println!("{}", row.get::<String>("Name")?);
    }
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
first
second
```

A program may change the things when it puts them back, so every program finds them as the README made them:

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    shop.execute("UPDATE [Fixture].[Things] SET ([Name]: 'changed') WHERE [Id] = 1")
        .await?;
    let changed = shop
        .execute("FROM [Fixture].[Things] WHERE [Id] = 1 SELECT [Name]")
        .await?;
    println!("{}", changed.rows()[0].get::<String>("Name")?);
    shop.execute("UPDATE [Fixture].[Things] SET ([Name]: 'first') WHERE [Id] = 1")
        .await?;
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
changed
```

A program may schedule a version when it calls it off and lets the version before it run on as it did:

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    shop.execute(
        "UPDATE [Fixture].[Rates]
         SET ([Rate]: 6)
         WHERE [Id] = 1
         VALID FROM '2099-01-01T00:00:00Z'",
    )
    .await?;
    shop.execute(
        "CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Fixture].[Rates]
         WHERE [Id] = 1
         UPDATE PREVIOUS VALID TO NULL",
    )
    .await?;
    println!("called off");
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
called off
```

The certificate the server presents, saved as the authority a program trusts by a program that keeps it only when its key has the fingerprint `MNEMIC_URL` carries, with crates `cargo add` adds from crates.io:

```shell
cargo add rustls
cargo add pem
```

```rust title="src/main.rs"
use std::env;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use mnemic::tls::CertificateDer;
use mnemic::{CertificateFingerprint, Config};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{aws_lc_rs, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme};

/// Accepts the certificate whose key has the fingerprint, and keeps it.
#[derive(Debug)]
struct ByFingerprint {
    fingerprint: CertificateFingerprint,
    kept: Mutex<Option<CertificateDer<'static>>>,
}

impl ServerCertVerifier for ByFingerprint {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if CertificateFingerprint::of_certificate(certificate).ok() != Some(self.fingerprint) {
            return Err(Error::General(
                "the certificate has another fingerprint".into(),
            ));
        }
        *self.kept.lock().unwrap() = Some(certificate.clone().into_owned());
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = aws_lc_rs::default_provider().signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, &algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = aws_lc_rs::default_provider().signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, &algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::parse(&env::var("MNEMIC_URL")?)?;
    let fingerprint = *config
        .certificate_fingerprint()
        .ok_or("MNEMIC_URL names no fingerprint")?;
    let verifier = Arc::new(ByFingerprint {
        fingerprint,
        kept: Mutex::new(None),
    });
    let tls = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    let name = ServerName::try_from(config.host().to_owned())?;
    let mut connection = ClientConnection::new(Arc::new(tls), name)?;
    let mut socket = TcpStream::connect((config.host(), config.port()))?;
    while connection.is_handshaking() {
        connection.complete_io(&mut socket)?;
    }

    let certificate = verifier
        .kept
        .lock()
        .unwrap()
        .take()
        .ok_or("no certificate came")?;
    let pem = pem::encode(&pem::Pem::new("CERTIFICATE", certificate.to_vec()));
    std::fs::write("authority.pem", pem)?;
    println!("saved the certificate with the fingerprint as authority.pem");
    Ok(())
}
```

It prints:

```text
saved the certificate with the fingerprint as authority.pem
```

```rust title="src/main.rs"
use std::env;

use mnemic::tls::{CertificateDer, PemObject};
use mnemic::{Config, Connection};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let authorities =
        CertificateDer::pem_file_iter("authority.pem")?.collect::<Result<Vec<_>, _>>()?;
    let url = env::var("MNEMIC_URL")?;
    let without_fingerprint = url.split('?').next().unwrap_or_default();
    let config = Config::parse(without_fingerprint)?.with_root_certificates(authorities);
    let shop = Connection::connect_with(&config).await?;
    println!("trusted by authority.pem: {}", shop.is_open());
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
trusted by authority.pem: true
```

A key and a certificate over it, which a program writes with rcgen:

```shell
cargo add rcgen
```

```rust title="src/main.rs"
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = rcgen::KeyPair::generate()?;
    let certificate =
        rcgen::CertificateParams::new(vec!["shop-app".to_owned()])?.self_signed(&key)?;
    std::fs::write("client.pem", certificate.pem())?;
    std::fs::write("client-key.pem", key.serialize_pem())?;
    println!("wrote client.pem and client-key.pem");
    Ok(())
}
```

It prints:

```text
wrote client.pem and client-key.pem
```

```rust title="src/main.rs"
use std::env;

use mnemic::{ClientCertificate, Config, Connection};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let certificate = ClientCertificate::from_pem(
        &std::fs::read("client.pem")?,
        &std::fs::read("client-key.pem")?,
    )?;
    let config = Config::parse(&env::var("MNEMIC_URL")?)?.with_client_certificate(certificate);
    let shop = Connection::connect_with(&config).await?;
    println!("connected with client.pem: {}", shop.is_open());
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
connected with client.pem: true
```
