# A guide whose README program javac warns about

The program uses a raw type, which `-Xlint:all -Werror` refuses.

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
import java.util.ArrayList;
import java.util.List;

public class Main {
    public static void main(String[] args) {
        List names = new ArrayList();
        names.add("raw");
        System.out.println(names);
    }
}
```

```shell
gradle --quiet run
```

It prints:

```text
[raw]
```

## Pages
