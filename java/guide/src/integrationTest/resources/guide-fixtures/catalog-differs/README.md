# A guide whose README makes a collection the sample database lacks

```kotlin title="settings.gradle.kts"
rootProject.name = "fixture"
```

```kotlin title="build.gradle.kts"
plugins {
    application
}

repositories {
    mavenCentral()
}

dependencies {
    implementation("io.mnemic:mnemic-client:1.0.0")
}

application {
    mainClass = "Main"
}
```

```java title="src/main/java/Main.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;
import java.util.List;

public class Main {
    public static void main(String[] args) {
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            for (String statement : List.of(
                    "BEGIN MIGRATION 0",
                    "CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA ([Id] INT32 PRIMARY KEY)",
                    "CREATE COLLECTION [Fixture].[Extra] WITH SCHEMA ([Id] INT32 PRIMARY KEY)",
                    "COMMIT MIGRATION")) {
                fixture.execute(statement);
            }
        }
        System.out.println("made");
    }
}
```

```shell
gradle --quiet run
```

It prints:

```text
made
```

## Pages

- [Listed](listed.md): a page the list links, which never runs, since the README fails first.
