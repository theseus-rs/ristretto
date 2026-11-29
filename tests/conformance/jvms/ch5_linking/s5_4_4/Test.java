import java.io.*;
import java.lang.invoke.*;
import java.lang.module.*;
import java.net.URI;
import java.util.*;
import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] target = ClassBuilder.of("modpub/Box")
            .withDefaultConstructor()
            .withField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "v", "I")
            .withMethod(ClassBuilder.ACC_STATIC, "<clinit>", "()V", 1, 0,
                c -> c.bipush(19).putstatic("modpub/Box", "v", "I").returnVoid())
            .build();
        ModuleDescriptor md = ModuleDescriptor.newModule("mod.pub").packages(Set.of("modpub")).exports("modpub").build();
        ModuleReference ref = new ModuleReference(md, URI.create("mem://mod.pub")) {
            @Override public ModuleReader open() {
                return new ModuleReader() {
                    @Override public Optional<URI> find(String n) { return Optional.empty(); }
                    @Override public Optional<InputStream> open(String n) {
                        return "modpub/Box.class".equals(n) ? Optional.of(new ByteArrayInputStream(target)) : Optional.empty();
                    }
                    @Override public java.util.stream.Stream<String> list() { return java.util.stream.Stream.of("modpub/Box.class"); }
                    @Override public void close() {}
                };
            }
        };
        ModuleFinder finder = new ModuleFinder() {
            @Override public Optional<ModuleReference> find(String name) { return "mod.pub".equals(name) ? Optional.of(ref) : Optional.empty(); }
            @Override public Set<ModuleReference> findAll() { return Set.of(ref); }
        };
        Configuration cfg = ModuleLayer.boot().configuration().resolve(finder, ModuleFinder.of(), Set.of("mod.pub"));
        ModuleLayer layer = ModuleLayer.boot().defineModulesWithOneLoader(cfg, Test.class.getClassLoader());
        Class<?> box = layer.findLoader("mod.pub").loadClass("modpub.Box");
        VarHandle vh = MethodHandles.lookup().findStaticVarHandle(box, "v", int.class);
        if ((int) vh.get() != 19) throw new AssertionError("exported module access");
        System.out.println("JVMS.5.4.4 passed");
    }
}
