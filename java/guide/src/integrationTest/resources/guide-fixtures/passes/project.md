# A page with a project of its own

A page with a block titled `build.gradle.kts` is a Gradle project of its own, which the test writes into an empty folder. A build's lines it shows are lines of its build file:

```kotlin
dependencies {
    implementation("io.mnemic:mnemic-client:1.0.0")
}
```

```kotlin title="settings.gradle.kts"
rootProject.name = "own"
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
    mainClass = "Own"
}
```

```java title="src/main/java/Own.java"
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Own {
    public static void main(String[] args) {
        try (Connection fixture = Mnemic.connect(System.getenv("MNEMIC_URL"))) {
            int notes = fixture.execute("FROM [Fixture].[Notes] SELECT [Id]").rows().size();
            System.out.println(notes + " note in a project of its own");
        }
    }
}
```

```shell
gradle --quiet run
```

It prints:

```text
1 note in a project of its own
```
