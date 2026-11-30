# A page that saves a server's certificate with openssl

```bash
openssl s_client \
  -connect db.example.com:5150 \
  </dev/null 2>/dev/null |
  openssl x509 \
  -out authority.pem
```

```powershell
$null | openssl s_client `
  -connect db.example.com:5150 `
  2>$null |
  openssl x509 `
  -out authority.pem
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
