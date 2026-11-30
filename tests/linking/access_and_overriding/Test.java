import java.io.InputStream;
import java.lang.classfile.*;
import java.lang.constant.*;
import java.lang.invoke.*;
import java.lang.module.*;
import java.net.URI;
import java.util.*;
import static java.lang.constant.ConstantDescs.*;

public class Test {
    static class PrivateBase {
        private String tag() { return "base-private"; }

        String callOwnTag() { return tag(); }
    }

    static class PrivateSub extends PrivateBase {
        public String tag() { return "sub-public"; }
    }

    static class SeparatePackageLoader extends ClassLoader {
        private final Map<String, byte[]> defs = new HashMap<>();

        SeparatePackageLoader() {
            super(Test.class.getClassLoader());
        }

        Class<?> define(String binaryName, byte[] bytes) {
            return defineClass(binaryName, bytes, 0, bytes.length);
        }

        void put(String binaryName, byte[] bytes) {
            defs.put(binaryName, bytes);
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (defs.containsKey(name)) {
                Class<?> c = findLoadedClass(name);
                if (c == null) {
                    byte[] bytes = defs.get(name);
                    c = defineClass(name, bytes, 0, bytes.length);
                }
                if (resolve) resolveClass(c);
                return c;
            }
            return super.loadClass(name, resolve);
        }
    }

    public static void main(String[] args) throws Throwable {
        runtimePackages();
        moduleExportAccess();
        privateNotOverridden();
        System.out.println("Access and overriding passed");
    }

    static void runtimePackages() throws Throwable {
        if (pkg.Peer.class.getName().isEmpty()) throw new AssertionError("peer");
        // Define pkg.Caller in a distinct ClassLoader while pkg.Peer lives in Test's loader.
        ClassDesc peer = ClassDesc.of("pkg.Peer");
        byte[] callerBytes = ClassFile.of().build(ClassDesc.of("pkg.Caller"), b -> {
            b.withMethodBody("readField", MethodTypeDesc.of(CD_int),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.getstatic(peer, "packageField", CD_int).ireturn());
            b.withMethodBody("callMethod", MethodTypeDesc.of(CD_int),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.invokestatic(peer, "packageMethod", MethodTypeDesc.of(CD_int)).ireturn());
        });
        SeparatePackageLoader otherLoader = new SeparatePackageLoader();
        Class<?> caller = otherLoader.define("pkg.Caller", callerBytes);
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        try {
            int ignored = (int) lookup.findStatic(caller, "readField", MethodType.methodType(int.class)).invokeExact();
            throw new AssertionError("different-loader same-package field access succeeded: " + ignored);
        } catch (IllegalAccessError expected) {}
        try {
            int ignored = (int) lookup.findStatic(caller, "callMethod", MethodType.methodType(int.class)).invokeExact();
            throw new AssertionError("different-loader same-package method access succeeded: " + ignored);
        } catch (IllegalAccessError expected) {}
    }

    static void moduleExportAccess() throws Throwable {
        byte[] apiBytes;
        try (InputStream in = modb.Api.class.getResourceAsStream("Api.class")) {
            if (in == null) throw new AssertionError("missing modb/Api.class");
            apiBytes = in.readAllBytes();
        }
        byte[] consumerBytes = ClassFile.of().build(ClassDesc.of("moda.Consumer"), b ->
            b.withMethodBody("callApi", MethodTypeDesc.of(CD_int),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.invokestatic(ClassDesc.of("modb.Api"), "value", MethodTypeDesc.of(CD_int)).ireturn()));

        // Case 1: mod.a requires mod.b, but mod.b does NOT export modb -> IllegalAccessError.
        int denied = runModulePair(apiBytes, consumerBytes, false);
        if (denied != -1) {
            throw new AssertionError("unexported package access succeeded: " + denied);
        }

        // Case 2: mod.a requires mod.b and mod.b exports modb to mod.a -> returns 77.
        int allowed = runModulePair(apiBytes, consumerBytes, true);
        if (allowed != 77) {
            throw new AssertionError("exported package access returned: " + allowed);
        }
    }

    static int runModulePair(byte[] apiBytes, byte[] consumerBytes, boolean exported) throws Throwable {
        ModuleDescriptor.Builder bDesc = ModuleDescriptor.newModule("mod.b").packages(Set.of("modb"));
        if (exported) {
            bDesc.exports("modb", Set.of("mod.a"));
        }
        ModuleDescriptor modB = bDesc.build();
        ModuleDescriptor modA = ModuleDescriptor.newModule("mod.a")
                .requires("mod.b")
                .packages(Set.of("moda"))
                .build();
        Map<String, ModuleReference> refs = Map.of(
                "mod.a", memoryRef(modA),
                "mod.b", memoryRef(modB));
        ModuleFinder finder = new ModuleFinder() {
            @Override
            public Optional<ModuleReference> find(String name) { return Optional.ofNullable(refs.get(name)); }
            @Override
            public Set<ModuleReference> findAll() { return Set.copyOf(refs.values()); }
        };
        ModuleLayer boot = ModuleLayer.boot();
        Configuration cfg = boot.configuration().resolve(finder, ModuleFinder.of(), Set.of("mod.a", "mod.b"));
        SeparatePackageLoader loader = new SeparatePackageLoader();
        loader.put("modb.Api", apiBytes);
        loader.put("moda.Consumer", consumerBytes);
        ModuleLayer.Controller controller = ModuleLayer.defineModules(cfg, List.of(boot), name -> loader);
        Class<?> consumer = Class.forName("moda.Consumer", false, loader);
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        controller.addExports(controller.layer().findModule("mod.a").orElseThrow(), "moda", Test.class.getModule());
        MethodHandle call = lookup.findStatic(consumer, "callApi", MethodType.methodType(int.class));
        try {
            return (int) call.invokeExact();
        } catch (IllegalAccessError expected) {
            return -1;
        }
    }

    static ModuleReference memoryRef(ModuleDescriptor descriptor) {
        return new ModuleReference(descriptor, URI.create("memory:/" + descriptor.name())) {
            @Override
            public ModuleReader open() { throw new AssertionError("loader supplies bytes"); }
        };
    }

    static void privateNotOverridden() {
        PrivateSub sub = new PrivateSub();
        PrivateBase baseView = sub;
        if (!"base-private".equals(baseView.callOwnTag()) || !"sub-public".equals(sub.tag())) {
            throw new AssertionError("private method was overridden: base=" + baseView.callOwnTag()
                    + " sub=" + sub.tag());
        }
    }
}
