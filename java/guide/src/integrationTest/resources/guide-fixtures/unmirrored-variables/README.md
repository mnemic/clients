# A guide whose pages set variables the guide test cannot mirror

The README's project depends on the client alone.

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
public class Main {
    public static void main(String[] args) {
        System.out.println("ready");
    }
}
```

```shell
gradle --quiet run
```

It prints:

```text
ready
```

## Pages

- [Listed](listed.md): a page that sets `MNEMIC_URL`, which the quickstart sets for every program of the guide.
- [Expanded](expanded.md): a page that sets a variable to a value that expands another one.
