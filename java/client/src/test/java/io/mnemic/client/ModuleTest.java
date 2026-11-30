// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.module.ModuleDescriptor;
import java.lang.module.ModuleFinder;
import java.net.URISyntaxException;
import java.nio.file.Path;
import java.util.Set;
import java.util.stream.Collectors;
import org.junit.jupiter.api.Test;

/**
 * The named module, as its jar declares it, exports only the API packages to applications, its internal ones to the
 * code generator alone, and needs nothing at run time but the JDK.
 */
class ModuleTest {
    @Test
    void theModuleExportsOnlyTheApiPackages() throws URISyntaxException {
        Path location = Path.of(Connection.class
                .getProtectionDomain()
                .getCodeSource()
                .getLocation()
                .toURI());
        ModuleDescriptor module =
                ModuleFinder.of(location).find("io.mnemic.client").orElseThrow().descriptor();
        Set<String> exported = module.exports().stream()
                .filter(each -> !each.isQualified())
                .map(ModuleDescriptor.Exports::source)
                .collect(Collectors.toSet());
        assertEquals(Set.of("io.mnemic.client", "io.mnemic.client.schema"), exported);
        for (ModuleDescriptor.Exports each : module.exports()) {
            if (each.isQualified()) {
                assertEquals(Set.of("io.mnemic.codegen"), each.targets(), each.source() + " is read by the generator");
            }
        }
        assertTrue(module.packages().contains("io.mnemic.client.internal.protocol"));
        for (ModuleDescriptor.Requires requires : module.requires()) {
            assertTrue(
                    requires.name().startsWith("java.")
                            || requires.modifiers().contains(ModuleDescriptor.Requires.Modifier.STATIC),
                    () -> requires + " is a run-time dependency");
        }
    }
}
