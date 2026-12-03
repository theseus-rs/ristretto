import java.io.*;
import java.lang.module.*;
import java.net.URI;
import java.nio.ByteBuffer;
import java.util.*;
import java.util.stream.Stream;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        ModuleLayer boot = ModuleLayer.boot();
        Checks.assertTrue(boot != null, "boot layer exists");
        Optional<Module> base = boot.findModule("java.base");
        Checks.assertTrue(base.isPresent(), "java.base in boot layer");
        Checks.assertTrue(base.get().isNamed(), "java.base is named");
        Checks.assertEquals(base.get().getName(), "java.base", "java.base name");
        Checks.assertTrue(base.get().isExported("java.lang"), "java.lang exported");

        // Build a synthetic in-memory module descriptor and define a child ModuleLayer
        ModuleDescriptor dynDesc = ModuleDescriptor.newModule("dyn.child")
            .requires("java.base")
            .exports("dyn.pkg")
            .build();
        ModuleReference dynRef = new ModuleReference(dynDesc, URI.create("mem:///dyn.child")) {
            @Override
            public ModuleReader open() {
                return new ModuleReader() {
                    @Override public Optional<URI> find(String name) { return Optional.empty(); }
                    @Override public Optional<InputStream> open(String name) { return Optional.empty(); }
                    @Override public Optional<ByteBuffer> read(String name) { return Optional.empty(); }
                    @Override public Stream<String> list() { return Stream.empty(); }
                    @Override public void close() {}
                };
            }
        };
        ModuleFinder finder = new ModuleFinder() {
            @Override
            public Optional<ModuleReference> find(String name) {
                return "dyn.child".equals(name) ? Optional.of(dynRef) : Optional.empty();
            }
            @Override
            public Set<ModuleReference> findAll() {
                return Collections.singleton(dynRef);
            }
        };

        Configuration cf = boot.configuration().resolve(finder, ModuleFinder.of(), Set.of("dyn.child"));
        ModuleLayer child = boot.defineModulesWithOneLoader(cf, ClassLoader.getSystemClassLoader());
        Optional<Module> found = child.findModule("dyn.child");
        Checks.assertTrue(found.isPresent(), "child layer contains dyn.child");
        Checks.assertTrue(found.get().isNamed(), "dyn.child is named");
        Checks.assertTrue(found.get().canRead(base.get()), "dyn.child reads java.base");
        Checks.assertTrue(found.get().isExported("dyn.pkg"), "dyn.pkg exported");
        Checks.assertEquals(child.parents().size(), 1, "one parent layer");
        Checks.assertTrue(child.parents().get(0) == boot, "parent is boot layer");

        System.out.println("API.MODULES.JPMS_DYNAMIC_LAYER passed");
    }
}
