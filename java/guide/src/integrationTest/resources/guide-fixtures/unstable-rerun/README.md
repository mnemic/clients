# A guide whose page prints otherwise when it runs again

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
                    "CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Text] STRING NOT NULL)",
                    "COMMIT MIGRATION",
                    "INSERT INTO [Fixture].[Notes] ([Id]: 1, [Text]: 'first')")) {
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

- [Listed](listed.md): a page whose program changes a note and puts it back, which leaves the database as it was, and prints the note's revision, which its second run does not print as its first did.
