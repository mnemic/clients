# A listed page

A block the test does not run passes, and one it would have to run fails:

```shell
openssl req -x509 -newkey ec -subj /CN=shop-app
```

```shell no-run
openssl version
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
