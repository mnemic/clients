# A guide whose page cuts a version's validity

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
                    "CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL)",
                    "COMMIT MIGRATION",
                    "INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')")) {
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

- [Listed](listed.md): a page whose program calls off a scheduled rate and leaves the current one ending in 2099.
