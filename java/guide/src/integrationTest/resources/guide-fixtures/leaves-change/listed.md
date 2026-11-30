# A listed page

```java title="src/main/java/Listed.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Listed {
    public static void main(String[] args) {
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            fixture.execute("INSERT INTO [Fixture].[Notes] ([Id]: 1) ON CONFLICT DO NOTHING");
            System.out.println("added");
        }
    }
}
```

It prints:

```text
added
```
