import java.io.*;
import java.lang.module.*;
import java.net.URI;
import java.util.*;
import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] apiBytes = ClassBuilder.of("modb/Api")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "value", "()I", 1, 0,
                c -> c.bipush(77).ireturn())
            .build();
        byte[] consumerBytes = ClassBuilder.of("moda/Consumer")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "callApi", "()I", 1, 0,
                c -> c.invokestatic("modb/Api", "value", "()I").ireturn())
            .build();
        if (runModulePair(apiBytes, consumerBytes, false) != -1) throw new AssertionError("unexported succeeded");
        if (runModulePair(apiBytes, consumerBytes, true) != 77) throw new AssertionError("exported failed");
        System.out.println("JVMS.5.4.4.EXPORT passed");
    }
    static int runModulePair(byte[] apiBytes, byte[] consumerBytes, boolean exported) throws Throwable {
        ModuleDescriptor.Builder bDesc = ModuleDescriptor.newModule("mod.b").packages(Set.of("modb"));
        if (exported) bDesc.exports("modb", Set.of("mod.a"));
        ModuleDescriptor modB = bDesc.build();
        ModuleDescriptor modA = ModuleDescriptor.newModule("mod.a").requires("mod.b").packages(Set.of("moda")).exports("moda").build();
        Map<String, ModuleReference> refs = Map.of("mod.a", memRef(modA), "mod.b", memRef(modB));
        ModuleFinder finder = new ModuleFinder() {
            @Override public Optional<ModuleReference> find(String n) { return Optional.ofNullable(refs.get(n)); }
            @Override public Set<ModuleReference> findAll() { return new HashSet<>(refs.values()); }
        };
        Configuration cfg = ModuleLayer.boot().configuration().resolve(finder, ModuleFinder.of(), Set.of("mod.a", "mod.b"));
        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader(), true);
        loader.put("modb.Api", apiBytes).put("moda.Consumer", consumerBytes);
        ModuleLayer layer = ModuleLayer.boot().defineModules(cfg, name -> loader);
        Class<?> consumer = layer.findLoader("mod.a").loadClass("moda.Consumer");
        try {
            return (Integer) consumer.getMethod("callApi").invoke(null);
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (e.getCause() instanceof IllegalAccessError) return -1;
            throw e.getCause();
        }
    }
    static ModuleReference memRef(ModuleDescriptor d) {
        return new ModuleReference(d, URI.create("mem://" + d.name())) {
            @Override public ModuleReader open() {
                return new ModuleReader() {
                    @Override public Optional<URI> find(String n) { return Optional.empty(); }
                    @Override public java.util.stream.Stream<String> list() { return java.util.stream.Stream.empty(); }
                    @Override public void close() {}
                };
            }
        };
    }
}
