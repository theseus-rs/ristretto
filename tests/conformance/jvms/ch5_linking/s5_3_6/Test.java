import java.io.InputStream;
import java.lang.module.*;
import java.net.URI;
import java.util.*;
import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("modx/Item").withDefaultConstructor().build();
        ModuleLayer l1 = makeLayer(bytes);
        ModuleLayer l2 = makeLayer(bytes);
        Class<?> c1 = l1.findLoader("mod.x").loadClass("modx.Item");
        Class<?> c2 = l2.findLoader("mod.x").loadClass("modx.Item");
        if (c1 == c2 || c1.getModule() == c2.getModule() || !"mod.x".equals(c1.getModule().getName())) {
            throw new AssertionError("sibling module layer identity");
        }
        System.out.println("JVMS.5.3.6 passed");
    }
    static ModuleLayer makeLayer(byte[] bytes) {
        ModuleDescriptor md = ModuleDescriptor.newModule("mod.x").packages(Set.of("modx")).exports("modx").build();
        ModuleReference ref = new ModuleReference(md, URI.create("mem://mod.x")) {
            @Override public ModuleReader open() {
                return new ModuleReader() {
                    @Override public Optional<URI> find(String n) { return Optional.empty(); }
                    @Override public Optional<InputStream> open(String n) {
                        return "modx/Item.class".equals(n) ? Optional.of(new java.io.ByteArrayInputStream(bytes)) : Optional.empty();
                    }
                    @Override public java.util.stream.Stream<String> list() { return java.util.stream.Stream.of("modx/Item.class"); }
                    @Override public void close() {}
                };
            }
        };
        ModuleFinder finder = new ModuleFinder() {
            @Override public Optional<ModuleReference> find(String name) { return "mod.x".equals(name) ? Optional.of(ref) : Optional.empty(); }
            @Override public Set<ModuleReference> findAll() { return Set.of(ref); }
        };
        Configuration cfg = ModuleLayer.boot().configuration().resolve(finder, ModuleFinder.of(), Set.of("mod.x"));
        return ModuleLayer.boot().defineModulesWithOneLoader(cfg, Test.class.getClassLoader());
    }
}
