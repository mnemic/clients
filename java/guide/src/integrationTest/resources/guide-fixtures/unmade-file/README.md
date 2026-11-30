# A guide whose page reads a file no block makes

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

- [Listed](listed.md): a page whose program reads `authority.pem`, which no block of the page makes, so the program fails where a reader's does.
