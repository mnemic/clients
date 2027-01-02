// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Ipv6;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;

/** Connection URLs by the grammar of the connection page's URLs section, its examples and its refusals included. */
class ConnectionUrlTest {
    @Test
    void theConnectionPagesExamplesReadAsItSays() {
        ConnectionUrl first = ConnectionUrl.parse("tcps://app:s3cret@db.example.com/shop");
        assertTrue(first.tls());
        assertEquals("db.example.com", first.host());
        assertEquals(5150, first.port());
        assertEquals("shop", first.database());
        assertEquals("app", first.user());
        assertEquals("s3cret", first.password());

        ConnectionUrl second = ConnectionUrl.parse("tcp://app:p%40ss@[::1]:6000/");
        assertFalse(second.tls());
        assertEquals("::1", second.host());
        assertEquals(6000, second.port());
        assertEquals("", second.database());
        assertEquals("p@ss", second.password());

        ConnectionUrl third = ConnectionUrl.parse("tcps://app@db.example.com:5150/my%20db");
        assertEquals("my db", third.database());
        assertEquals("app", third.user());
        assertEquals("", third.password());
    }

    @ParameterizedTest
    @CsvSource(
            delimiter = '|',
            value = {
                "TCP://h|h|5150|",
                "tcp://h:1|h|1|",
                "tcp://h:65535/db|h|65535|db",
                "tcp://h/|h|5150|",
                "tcp://u:a:b:c@h|h|5150|",
                "tcp://[2001:db8::1]:7/x|2001:db8::1|7|x",
                "tcp://[::ffff:192.0.2.1]|::ffff:192.0.2.1|5150|",
                "tcp://192.0.2.1:80/%E6%97%A5|192.0.2.1|80|日",
                "tcp://h/%2F|h|5150|/"
            })
    void aUrlNamesItsHostPortAndDatabase(String url, String host, int port, String database) {
        ConnectionUrl parsed = ConnectionUrl.parse(url);
        assertEquals(host, parsed.host());
        assertEquals(port, parsed.port());
        assertEquals(database == null ? "" : database, parsed.database());
    }

    @Test
    void thePasswordHoldsEveryColonAfterTheFirst() {
        assertEquals("a:b:c", ConnectionUrl.parse("tcp://u:a:b:c@h").password());
    }

    @ParameterizedTest
    @ValueSource(
            strings = {
                "http://h/db",
                "tcp:/h/db",
                "tcp://h/db?x=1",
                "tcp://h/db#frag",
                "tcp://h/shop/x",
                "tcp://h/shop/",
                "tcp://a@b@h/db",
                "tcp://u:p%4@h",
                "tcp://u:p%zz@h",
                "tcp://u@h/%ff",
                "tcp://u@h/%ED%A0%80",
                "tcp:///db",
                "tcp://:5150/db",
                "tcp://h:/db",
                "tcp://h:0",
                "tcp://h:65536",
                "tcp://h:123456",
                "tcp://h:-1",
                "tcp://[not-ipv6]/db",
                "tcp://[fe80::1%25eth0]/db",
                "tcp://[::1/db",
                "tcp://[::1]x/db",
                "tcp://h%41/db",
                "tcp://[1:2:3:4:5:6:7:8:9]/",
                "tcp://[1::2::3]/",
                "tcp://:password@h/db",
                "tcp://@h/db"
            })
    void aUrlTheGrammarDoesNotDefineIsRefused(String url) {
        assertThrows(IllegalArgumentException.class, () -> ConnectionUrl.parse(url));
    }

    @ParameterizedTest
    @ValueSource(
            strings = {
                "tcp://app:s3/cret@h/db",
                "tcp://app:s3?cret@h/db",
                "tcp://app:s3#cret@h/db",
                "tcp://app:s3@cret@h/db",
                "tcp://app:s3%cret@h/db",
                "tcp://app:12/s3cret@h/db",
                "tcp://app:x[s3cret/y@h/db"
            })
    void aRefusalQuotesNothingOfAPasswordThatWasNotEncoded(String url) {
        String message = assertThrows(ConnectionUrl.Refused.class, () -> ConnectionUrl.parse(url))
                .toString();
        assertFalse(message.contains("s3") || message.contains("cret"), message);
    }

    @Test
    void theTextOfAUrlShowsNoPassword() {
        ConnectionUrl url = ConnectionUrl.parse("tcp://app:s3cret@a,b:6000/shop?set.x=hidden");
        assertEquals("tcp://app@a:5150,b:6000/shop", url.toString());
        assertEquals("tcp://app@b:6000/shop", url.at(url.addresses().getLast()).toString());
    }

    @ParameterizedTest
    @ValueSource(strings = {"::", "::1", "1::", "1:2:3:4:5:6:7:8", "1::8", "::ffff:1.2.3.4", "a:B:c:D:e:F:0:1"})
    void anIpv6AddressIsRecognized(String address) {
        assertTrue(Ipv6.isAddress(address));
    }

    @ParameterizedTest
    @ValueSource(strings = {"", ":", "1:2:3:4:5:6:7", "12345::", "::1.2.3", "::256.1.1.1", "::01.1.1.1", "g::"})
    void anIpv6TextOfNoAddressIsRefused(String address) {
        assertFalse(Ipv6.isAddress(address));
    }
}
