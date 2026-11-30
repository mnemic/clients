// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.net.InetAddress;
import java.net.UnknownHostException;
import java.net.spi.InetAddressResolver;
import java.net.spi.InetAddressResolverProvider;
import java.util.stream.Stream;

/**
 * Host names the tests resolve to chosen addresses, through the JDK's resolver SPI (JEP 418), every other name through
 * the platform's resolver: {@link #TWO_ADDRESSES} resolves to an address nobody listens on, then to 127.0.0.1.
 */
final class TestResolver {
    /** A name whose first address refuses the connection and whose second is the loopback a test server listens on. */
    static final String TWO_ADDRESSES = "two-addresses.mnemic.test";

    /** How long a name {@link #slow()} gives takes to resolve, to the loopback. */
    static final java.time.Duration SLOW = java.time.Duration.ofSeconds(3);

    private static final java.util.concurrent.atomic.AtomicInteger SLOW_NAMES =
            new java.util.concurrent.atomic.AtomicInteger();

    /** A name of its own, which no cache answers, that resolves only after {@link #SLOW}. */
    static String slow() {
        return "slow-" + SLOW_NAMES.incrementAndGet() + ".mnemic.test";
    }

    private TestResolver() {}

    /** Registered in {@code META-INF/services/java.net.spi.InetAddressResolverProvider}. */
    public static final class Provider extends InetAddressResolverProvider {
        @Override
        public InetAddressResolver get(Configuration configuration) {
            InetAddressResolver platform = configuration.builtinResolver();
            return new InetAddressResolver() {
                @Override
                public Stream<InetAddress> lookupByName(String host, LookupPolicy policy) throws UnknownHostException {
                    if (host.startsWith("slow-") && host.endsWith(".mnemic.test")) {
                        try {
                            Thread.sleep(SLOW);
                        } catch (InterruptedException interrupted) {
                            Thread.currentThread().interrupt();
                        }
                        return Stream.of(InetAddress.getByAddress(host, new byte[] {127, 0, 0, 1}));
                    }
                    if (host.equals(TWO_ADDRESSES)) {
                        // 127.0.0.2 is loopback on most systems and nothing listens on it; refused at once.
                        return Stream.of(
                                InetAddress.getByAddress(host, new byte[] {127, 0, 0, 2}),
                                InetAddress.getByAddress(host, new byte[] {127, 0, 0, 1}));
                    }
                    return platform.lookupByName(host, policy);
                }

                @Override
                public String lookupByAddress(byte[] address) throws UnknownHostException {
                    return platform.lookupByAddress(address);
                }
            };
        }

        @Override
        public String name() {
            return "mnemic-test";
        }
    }
}
