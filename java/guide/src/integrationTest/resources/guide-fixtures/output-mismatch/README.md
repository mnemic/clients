# A guide whose output block is wrong

The program prints what its output block does not show, so the page fails.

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
        System.out.println("ELE-2001: Aurora headphones");
        System.out.println("CMP-1102: Ergonomic mouse");
    }
}
```

```shell
gradle --quiet run
```

It prints:

```text
ELE-2001: Aurora headphones
CMP-1101: Ergonomic mouse
```

## Pages
