# A listed page

The page runs in the README's project. Its program is a file of that project, which the test compiles against the class path the project resolves and runs on it:

```java title="src/main/java/Listed.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Listed {
    public static void main(String[] args) {
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            System.out.println(fixture.execute("FROM [Fixture].[Notes] SELECT [Id]").rows().size() + " note");
        }
    }
}
```

It prints:

```text
1 note
```

A block of build lines adds the generator's library and a task to the README's build, which the programs after it compile against:

```kotlin
dependencies {
    implementation("io.mnemic:mnemic-codegen:1.0.0")
}

tasks.register("greet") {
    doLast {
        println("hello from the README's project")
    }
}
```

```java title="src/main/java/Names.java"
import io.mnemic.codegen.Generator;

public class Names {
    public static void main(String[] args) {
        System.out.println(Generator.class.getSimpleName());
    }
}
```

It prints:

```text
Generator
```

A task of the project runs with Gradle, and the test compares what it prints:

```shell
gradle --quiet greet
```

It prints:

```text
hello from the README's project
```

The generator's command runs once a block downloads its jar, a block the test does not run, and the test compares what the command prints:

```shell no-run
curl --fail --location --remote-name https://repo1.maven.org/maven2/io/mnemic/mnemic-codegen/1.0.0/mnemic-codegen-1.0.0-standalone.jar
```

```shell
java -jar mnemic-codegen-1.0.0-standalone.jar --help
```

It prints:

```text
Usage: mnemic-codegen --url <tcps://user:password@host:port/database> --out <File.java> [options]
...
```

A shell block sets variables for the programs after it, in bash and in PowerShell alike, and the quickstart's user and password stand for the TLS server's:

```bash
export FIXTURE_USER=sa
export FIXTURE_PASSWORD=change-this-local-password
```

```powershell
$env:FIXTURE_USER = 'sa'
$env:FIXTURE_PASSWORD = "change-this-local-password"
```

```java title="src/main/java/Credentials.java"
import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.Mnemic;

public class Credentials {
    public static void main(String[] args) {
        ConnectionOptions options = ConnectionOptions.builder()
                .credentials(System.getenv("FIXTURE_USER"), System.getenv("FIXTURE_PASSWORD"))
                .build();
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"), options)) {
            System.out.println("signed in as " + System.getenv("FIXTURE_USER") + ", open " + fixture.isOpen());
        }
    }
}
```

It prints:

```text
signed in as sa, open true
```

`keytool` runs as the test's JDK holds it, in the page's folder, where the program after it finds the file it wrote:

```shell
# A key store of one key, which a page makes for the program after it.
keytool -genkeypair -keyalg EC -dname CN=fixture -keystore fixture.p12 -storepass fixture-password
```

```java title="src/main/java/Keys.java"
import java.io.InputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;

public class Keys {
    public static void main(String[] args) throws Exception {
        KeyStore store = KeyStore.getInstance("PKCS12");
        try (InputStream in = Files.newInputStream(Path.of("fixture.p12"))) {
            store.load(in, "fixture-password".toCharArray());
        }
        System.out.println(store.size() + " key");
    }
}
```

It prints:

```text
1 key
```
