# A guide that uses every mechanism

The README is a Gradle project: the guide test writes the blocks titled `settings.gradle.kts` and `build.gradle.kts` into an empty folder, with this build's Maven repository in place of the client's on Maven Central, writes the program into it as its title says, and runs it with `gradle --quiet run`, `MNEMIC_URL` set. It compares what the program printed on standard output, never on standard error, with the output block, where `<n>` stands for a number and a line of `...` for any number of lines. A fence's words after its language, such as `generated`, are read and ignored.

```kotlin title="settings.gradle.kts"
rootProject.name = "fixture"
```

```kotlin title="build.gradle.kts" generated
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

The program makes a collection on the guide's database, which every later page runs on:

```java title="src/main/java/Main.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;
import java.util.List;

public class Main {
    public static void main(String[] args) {
        System.err.println("a warning, which the output block does not show");
        String url = System.getenv("MNEMIC_URL");
        System.out.println("MNEMIC_URL: tcps " + url.startsWith("tcps://sa:") + ", fingerprint "
                + url.contains("?fingerprint=") + "   ");
        try (Connection fixture = Mnemic.connect(url)) {
            for (String statement : List.of(
                    "BEGIN MIGRATION 0",
                    "CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA ([Id] INT32 PRIMARY KEY)",
                    "COMMIT MIGRATION",
                    "INSERT INTO [Fixture].[Notes] ([Id]: 1)")) {
                fixture.execute(statement);
            }
        }
        System.out.println("length " + url.length());
        System.out.println("a line the block leaves out");
        System.out.println("another");
        System.out.println("done");
    }
}
```

Run it with Gradle:

```shell
gradle --quiet run
```

It prints:

```text
MNEMIC_URL: tcps true, fingerprint true
length <n>
...
done
```

A statement shown, never run:

```sql
FROM [Fixture].[Notes] SELECT [Id]
```

## Pages

- [Listed](listed.md): a page the list links, which runs too, on the database the README left, in the README's project.
- [Project](project.md): a page with a Gradle project of its own.
