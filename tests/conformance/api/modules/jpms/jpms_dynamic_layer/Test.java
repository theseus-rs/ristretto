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
        String classEntry = "dyn/pkg/Probe.class";
        String resource = "dyn/pkg/probe.bin";
        URI classUri = Objects.requireNonNull(Test.class.getResource("/" + classEntry)).toURI();
        Map<String, byte[]> contents;
        try (InputStream in = classUri.toURL().openStream()) {
            byte[] bytecode = in.readAllBytes();
            contents = Map.of(classEntry, bytecode, resource, bytecode);
        }
        ModuleReference dynRef = new ModuleReference(dynDesc, URI.create("mem:///dyn.child")) {
            @Override
            public ModuleReader open() {
                return new ModuleReader() {
                    @Override public Optional<URI> find(String name) { return contents.containsKey(name)
                        ? Optional.of(classUri) : Optional.empty(); }
                    @Override public Optional<InputStream> open(String name) {
                        return Optional.ofNullable(contents.get(name)).map(ByteArrayInputStream::new);
                    }
                    @Override public Optional<ByteBuffer> read(String name) {
                        return Optional.ofNullable(contents.get(name)).map(ByteBuffer::wrap);
                    }
                    @Override public Stream<String> list() { return contents.keySet().stream(); }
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

        Class<?> first = Class.forName(found.get(), "dyn.pkg.Probe");
        Checks.assertTrue(first != null && first.getModule() == found.get(), "class belongs to child module");
        Checks.assertTrue(first.getClassLoader() == child.findLoader("dyn.child"), "class belongs to child loader");
        Checks.assertEquals(first.getMethod("moduleName").invoke(null), "dyn.child", "reflective named module");
        Checks.assertTrue(Class.forName(found.get(), "java.lang.Object") == null, "lookup is limited to its module");

        ModuleLayer.Controller controller = ModuleLayer.defineModulesWithManyLoaders(cf, List.of(boot), Test.class.getClassLoader());
        Module sibling = controller.layer().findModule("dyn.child").orElseThrow();
        Class<?> second = Class.forName(sibling, "dyn.pkg.Probe");
        Checks.assertTrue(second != null && second != first && second.getModule() == sibling, "independent class identity");
        Checks.assertTrue(!first.isAssignableFrom(second), "independent layer types");
        Checks.assertTrue(sibling.getResourceAsStream(resource) == null, "resource is encapsulated");
        controller.addOpens(sibling, "dyn.pkg", Test.class.getModule());
        try (InputStream in = sibling.getResourceAsStream(resource)) {
            Checks.assertTrue(in != null && Arrays.equals(in.readAllBytes(), contents.get(resource)), "open resource contents");
        }
        Checks.assertTrue(found.get().getResourceAsStream(resource) == null, "opening a sibling does not affect the first layer");

        System.out.println("API.MODULES.JPMS_DYNAMIC_LAYER passed");
    }
}
