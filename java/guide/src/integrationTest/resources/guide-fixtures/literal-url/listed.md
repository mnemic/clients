# A listed page

```java
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;

public class Listed {
    public static void main(String[] args) {
        try (Connection shop = Mnemic.connect("tcps://sa:password@localhost:5150/shop")) {
            System.out.println(shop.database());
        }
    }
}
```

It prints:

```text
shop
```
