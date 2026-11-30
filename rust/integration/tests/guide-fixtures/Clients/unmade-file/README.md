# A guide whose program reads a file no command made

## Install

```shell
cargo add mnemic
```

```shell
cargo new fixture --vcs none
cd fixture
cargo add mnemic
cargo add tokio --features macros,rt-multi-thread
```

## The examples' collections

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    for statement in [
        "BEGIN MIGRATION 0",
        "CREATE COLLECTION [Fixture].[Things] WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Name] STRING NOT NULL
)",
        "CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Rate] INT32 NOT NULL
)",
        "COMMIT MIGRATION",
        "INSERT INTO [Fixture].[Things] (([Id]: 1, [Name]: 'first'), ([Id]: 2, [Name]: 'second'))",
        "INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')",
    ] {
        shop.execute(statement).await?;
    }
    println!("created the things");
    shop.close().await?;
    Ok(())
}
```

```shell
cargo run
```

It prints:

```text
created the things
```

## A first program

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

## Pages
