# A listed page

```java
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Listed {
    public static void main(String[] args) {
        try (Connection shop = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            shop.execute("BEGIN MIGRATION 1");
            System.out.println("migrating");
        }
    }
}
```

It prints:

```text
migrating
```
