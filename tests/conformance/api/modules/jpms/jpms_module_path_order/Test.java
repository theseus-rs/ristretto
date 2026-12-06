import java.io.IOException;
import java.lang.module.FindException;
import java.lang.module.ModuleFinder;
import java.lang.module.ModuleReference;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Set;
import java.util.jar.JarEntry;
import java.util.jar.JarOutputStream;
import support.Checks;

public class Test {
    private static void writeJar(Path path, String headers, String pkg) throws IOException {
        try (JarOutputStream jar = new JarOutputStream(Files.newOutputStream(path))) {
            jar.putNextEntry(new JarEntry("META-INF/MANIFEST.MF"));
            jar.write(("Manifest-Version: 1.0\r\n" + headers + "\r\n").getBytes(StandardCharsets.UTF_8));
            jar.closeEntry();
            jar.putNextEntry(new JarEntry(pkg + "/Marker.class"));
            jar.closeEntry();
        }
    }

    private static void checkOrder(Path first, Path second, Path fallback, String pkg) {
        ModuleFinder finder = ModuleFinder.of(first, second, fallback);
        ModuleReference selected = finder.find("selected.module").orElseThrow();
        Checks.assertEquals(first.toUri(), selected.location().orElseThrow(), "first module path");
        Checks.assertTrue(selected.descriptor().isAutomatic(), "automatic descriptor");
        Checks.assertEquals(Set.of(pkg), selected.descriptor().packages(), "winning package");
        Checks.assertEquals(fallback.toUri(), finder.find("file.name").orElseThrow().location().orElseThrow(), "filename fallback");
        Checks.assertTrue(!finder.find("entry.only").isPresent(), "named section scope");
        Checks.assertEquals(2, finder.findAll().size(), "unique modules");
    }

    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("jpms-order");
        Path first = dir.resolve("one.jar");
        Path second = dir.resolve("two.jar");
        Path fallback = dir.resolve("file-name-2.0.jar");
        try {
            writeJar(first, "automatic-module-name: selected.\r\n module\r\n", "first");
            writeJar(second, "Automatic-Module-Name: selected.module\r\n", "second");
            writeJar(fallback, "\r\nName: fixture\r\nAutomatic-Module-Name: entry.only\r\n", "third");
            checkOrder(first, second, fallback, "first");
            checkOrder(second, first, fallback, "second");
            try {
                ModuleFinder.of(dir).findAll();
                throw new AssertionError("duplicate modules in one path entry");
            } catch (FindException expected) {
                Checks.assertTrue(expected.getMessage().contains("selected.module"), "conflicting module name");
            }
        } finally {
            Files.deleteIfExists(fallback);
            Files.deleteIfExists(second);
            Files.deleteIfExists(first);
            Files.deleteIfExists(dir);
        }
        System.out.println("API.MODULES.JPMS_MODULE_PATH_ORDER passed");
    }
}
