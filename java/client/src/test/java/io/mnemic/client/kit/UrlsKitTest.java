// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;

import io.mnemic.client.SessionParameter;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.testing.Kit;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.api.Named;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Every vector of the kit's {@code urls.json}: each accepted URL read to the parts beside it, its certificate
 * fingerprint compared as the canonical text of the bytes it names, and each refused URL refused before any connection
 * opens, by the rule the vector names.
 */
class UrlsKitTest {
    private static final Map<String, Object> URLS = Kit.load("urls.json");

    static Stream<Arguments> accepted() {
        return Kit.objects(URLS, "accepted").stream()
                .map(entry -> Arguments.of(Named.of(Kit.string(entry, "name"), entry)));
    }

    static Stream<Arguments> refused() {
        return Kit.objects(URLS, "refused").stream()
                .map(entry -> Arguments.of(Named.of(Kit.string(entry, "name"), entry)));
    }

    @ParameterizedTest
    @MethodSource("accepted")
    void readsTheAcceptedUrlToItsParts(Map<String, Object> entry) {
        ConnectionUrl url = ConnectionUrl.parse(Kit.string(entry, "url"));
        assertEquals(Kit.string(entry, "scheme"), url.tls() ? "tcps" : "tcp", "scheme");
        assertEquals(entry.get("user"), url.hasUserInfo() ? url.user() : null, "user");
        assertEquals(entry.get("password"), url.hasPassword() ? url.password() : null, "password");
        assertEquals(Kit.string(entry, "host"), url.host(), "host");
        assertEquals(Kit.integer(entry, "port"), url.port(), "port");
        assertEquals(Kit.string(entry, "database"), url.database(), "database");
        assertEquals(entry.get("serverLevel"), url.serverLevel(), "serverLevel");
        assertEquals(entry.get("fingerprint"), url.fingerprint(), "fingerprint");
        List<Object> fingerprints = url.fingerprint() == null ? List.of() : List.of(url.fingerprint());
        assertEquals(entry.getOrDefault("fingerprints", fingerprints), url.fingerprints(), "fingerprints");
        List<Address> addresses = new ArrayList<>(List.of(new Address(url.host(), url.port())));
        if (entry.containsKey("addresses")) {
            addresses.clear();
            for (Map<String, Object> address : Kit.objects(entry, "addresses")) {
                addresses.add(new Address(Kit.string(address, "host"), Kit.integer(address, "port")));
            }
        }
        assertEquals(addresses, url.addresses(), "addresses");
        assertEquals(
                entry.get("reads"), url.reads() == null ? null : url.reads().text(), "reads");
        assertEquals(entry.get("direct"), url.direct(), "direct");
        assertEquals(
                entry.get("group"), url.group() == null ? null : url.group().toString(), "group");
        assertEquals(
                entry.containsKey("stalenessMs") ? Duration.ofMillis(Kit.integer(entry, "stalenessMs")) : null,
                url.staleness(),
                "staleness");
        List<SessionParameter> parameters = new ArrayList<>();
        if (entry.containsKey("sessionParameters")) {
            for (Map<String, Object> parameter : Kit.objects(entry, "sessionParameters")) {
                parameters.add(
                        new SessionParameter(Kit.string(parameter, "name"), Kit.string(parameter, "value"), false));
            }
        }
        assertEquals(parameters, url.sessionParameters(), "sessionParameters");
    }

    @ParameterizedTest
    @MethodSource("refused")
    void refusesTheUrlByItsRule(Map<String, Object> entry) {
        ConnectionUrl.Refused refused =
                assertThrows(ConnectionUrl.Refused.class, () -> ConnectionUrl.parse(Kit.string(entry, "url")));
        assertEquals(Kit.string(entry, "rule"), refused.rule(), refused.getMessage());
        assertFalse(refused.getMessage().contains(Kit.string(entry, "url")), "a refusal quotes no URL");
    }
}
