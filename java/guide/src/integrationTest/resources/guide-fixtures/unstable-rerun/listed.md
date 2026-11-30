# A listed page

```java title="src/main/java/Listed.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Listed {
    public static void main(String[] args) {
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            fixture.execute("UPDATE [Fixture].[Notes] SET ([Text]: 'changed') WHERE [Id] = 1");
            fixture.execute("UPDATE [Fixture].[Notes] SET ([Text]: 'first') WHERE [Id] = 1");
            Object revision = fixture.execute("""
                    FROM [Fixture].[Notes]
                    WHERE [Id] = 1
                    SELECT [Meta].[Revision] AS [Revision]""").rows().getFirst().get("Revision");
            System.out.println("revision " + revision);
        }
    }
}
```

It prints:

```text
revision 3
```
