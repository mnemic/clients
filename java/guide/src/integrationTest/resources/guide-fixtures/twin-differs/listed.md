# A listed page

Set the note the program prints:

```bash
export SHOP_NOTE=third
```

```powershell
$env:SHOP_NOTE = "fourth"
```

```java title="src/main/java/Listed.java"
public class Listed {
    public static void main(String[] args) {
        System.out.println(System.getenv("SHOP_NOTE"));
    }
}
```

It prints:

```text
third
```
