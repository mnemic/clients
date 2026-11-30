# A listed page

```java title="src/main/java/Listed.java"
import java.nio.file.Files;
import java.nio.file.Path;

public class Listed {
    public static void main(String[] args) throws Exception {
        System.out.println(Files.readString(Path.of("authority.pem")).lines().count() + " lines");
    }
}
```

It prints:

```text
<n> lines
```
