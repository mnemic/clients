// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import org.junit.jupiter.api.Test;

/**
 * TLS options given with a {@code tcp://} URL, which connects without TLS, are refused before a socket opens, by a
 * connection and a pool alike, as every client refuses them, rather than ignored: the port here has no listener, so an
 * open that went on to connect would fail otherwise.
 */
class PlainUrlTlsOptionsTest {
    private static final String URL = "tcp://a:b@127.0.0.1:1/shop";

    private static final String REFUSAL = "TLS options were given for a tcp:// URL, which connects without TLS. Use a"
            + " tcps:// URL to connect over TLS, or give no TLS options.";

    private static ConnectionOptions withTls() {
        return ConnectionOptions.builder()
                .tls(TlsOptions.builder()
                        .fingerprint("00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF")
                        .build())
                .build();
    }

    @Test
    void aConnectionRefusesThemBeforeASocketOpens() {
        IllegalArgumentException refused = assertThrows(
                IllegalArgumentException.class,
                () -> Mnemic.connect(URL, withTls()).close());
        assertEquals(REFUSAL, refused.getMessage());
    }

    @Test
    void aPoolRefusesThemBeforeItOpensAny() {
        IllegalArgumentException refused = assertThrows(
                IllegalArgumentException.class,
                () -> ConnectionPool.open(
                                URL, PoolOptions.builder().connection(withTls()).build())
                        .close());
        assertEquals(REFUSAL, refused.getMessage());
    }
}
