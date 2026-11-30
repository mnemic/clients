# A listed page

A configuration made by a delegate Gradle 9.6 deprecates:

```kotlin
val tools by configurations.creating
```

```java title="src/main/java/Listed.java"
public class Listed {
    public static void main(String[] args) {
        System.out.println("listed");
    }
}
```

It prints:

```text
listed
```
