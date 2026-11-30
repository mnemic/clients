# A page that renames a thing

```rust title="src/main.rs"
use std::env;

use mnemic::Connection;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shop = Connection::connect(&env::var("MNEMIC_URL")?).await?;
    shop.execute("UPDATE [Fixture].[Things] SET ([Name]: 'renamed') WHERE [Id] = 2")
        .await?;
    println!("renamed");
    shop.close().await?;
    Ok(())
}
```

It prints:

```text
renamed
```
