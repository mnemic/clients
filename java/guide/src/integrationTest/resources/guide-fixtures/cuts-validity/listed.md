# A listed page

```java title="src/main/java/Listed.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Listed {
    public static void main(String[] args) {
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            fixture.execute("""
                    UPDATE [Fixture].[Rates]
                    SET ([Rate]: 6)
                    WHERE [Id] = 1
                    VALID FROM '2099-01-01T00:00:00Z'""");
            fixture.execute("""
                    CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Fixture].[Rates]
                    WHERE [Id] = 1""");
            System.out.println("called off, the rate ending in 2099");
        }
    }
}
```

It prints:

```text
called off, the rate ending in 2099
```
