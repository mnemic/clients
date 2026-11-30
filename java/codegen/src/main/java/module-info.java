// SPDX-License-Identifier: Apache-2.0

/**
 * The Mnemic code generator for Java: reads a database's catalog over MQL and writes Java records of its collections,
 * which the client's {@link io.mnemic.client.RecordDecoder} decodes rows into. {@link io.mnemic.codegen.Main} is the
 * command {@code mnemic-codegen}; {@link io.mnemic.codegen.Catalog} and {@link io.mnemic.codegen.Generator} do the same
 * from code.
 */
@org.jspecify.annotations.NullMarked
module io.mnemic.codegen {
    requires transitive io.mnemic.client;

    exports io.mnemic.codegen;
}
