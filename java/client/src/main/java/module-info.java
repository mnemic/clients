// SPDX-License-Identifier: Apache-2.0

/**
 * The Mnemic client: MQL over Mnemic's wire protocol, with exact values and no runtime dependency. Applications read its API
 * packages; the code generator, released with it, also reads the URL grammar and the white space rule of its internal
 * packages, so its command refuses a mistaken option by the client's own rules before it connects.
 */
// The code generator's module is another project of the build, which is not on the client's own module path.
@SuppressWarnings("module")
@org.jspecify.annotations.NullMarked
module io.mnemic.client {
    requires static transitive org.jspecify;

    exports io.mnemic.client;
    exports io.mnemic.client.schema;
    exports io.mnemic.client.internal.protocol to
            io.mnemic.codegen;
    exports io.mnemic.client.internal.transport to
            io.mnemic.codegen;
}
