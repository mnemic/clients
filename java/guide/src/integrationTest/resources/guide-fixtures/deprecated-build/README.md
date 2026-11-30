# A guide whose page adds build lines that Gradle deprecates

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

- [Listed](listed.md): a page whose build lines use a delegate Gradle deprecates, which the README's project refuses as an error.
