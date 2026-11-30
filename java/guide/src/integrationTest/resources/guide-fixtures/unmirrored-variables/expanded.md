# An expanded page

```powershell
$env:SHOP_DB_PASSWORD = "$env:MNEMIC_ROOT_PASSWORD"
```

```java title="src/main/java/Expanded.java"
public class Expanded {
    public static void main(String[] args) {
        System.out.println("password set " + (System.getenv("SHOP_DB_PASSWORD") != null));
    }
}
```

It prints:

```text
password set true
```
