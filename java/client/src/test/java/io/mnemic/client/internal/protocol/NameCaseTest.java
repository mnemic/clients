// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;

/**
 * Names compare by Unicode 16.0's simple uppercase mappings, U+0131 and U+017F kept, from the table the client embeds,
 * which is the repository's shared {@code unicode/name-case-16.0.0.txt} byte for byte, whatever Unicode version the JDK
 * runs.
 */
class NameCaseTest {
    @Test
    void theEmbeddedTableIsTheRepositorysOwn() throws IOException {
        Path shared = Path.of(System.getProperty("mnemic.spec"))
                .resolveSibling("unicode")
                .resolve("name-case-16.0.0.txt");
        byte[] embedded;
        try (InputStream in = Text.class.getResourceAsStream("name-case-16.0.0.txt")) {
            embedded = in.readAllBytes();
        }
        assertArrayEquals(Files.readAllBytes(shared), embedded);
    }

    @Test
    void namesFoldByUnicode16AndNotByTheJdk() {
        assertEquals("SHOP", Text.foldCase("shop"));
        assertEquals("Ƛ", Text.foldCase("ƛ"), "Unicode 16.0 added U+019B to U+A7DC");
        assertEquals("Ɤ", Text.foldCase("ɤ"));
        assertEquals("𐵐", Text.foldCase("𐵰"), "a Garay small letter to its capital");
        assertEquals("ıſ", Text.foldCase("ıſ"), "U+0131 and U+017F keep their case");
        assertEquals("꟏", Text.foldCase("꟏"), "a mapping Unicode 17.0 added is not applied");
        assertEquals("STRASSE", Text.foldCase("STRASSE"));
        assertEquals("ß", Text.foldCase("ß"), "only simple mappings: ß has no simple uppercase");
        assertTrue(Text.sameName("[Odd Names].[ƛ]", "[ODD NAMES].[Ƛ]"));
        assertFalse(Text.sameName("ı", "I"));
    }
}
