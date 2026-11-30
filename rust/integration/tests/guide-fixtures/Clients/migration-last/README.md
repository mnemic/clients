# A guide whose migrating page is listed first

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

## Pages

- [codegen.md](codegen.md): a page the list links.
- [listed.md](listed.md): a page the list links.
