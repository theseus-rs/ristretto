import java.lang.classfile.*;
import java.lang.constant.*;
import java.lang.invoke.MethodHandles;
import java.util.HashMap;
import java.util.Map;
import static java.lang.constant.ConstantDescs.*;

public class Test {
    public static final class FinalSuper {}

    public static class BaseWithFinal {
        public final void locked() {}
    }

    public static class OrdinaryClass {}

    public interface OrdinaryInterface {}

    static class MemoryLoader extends ClassLoader {
        private final Map<String, byte[]> definitions = new HashMap<>();

        MemoryLoader() {
            super(Test.class.getClassLoader());
        }

        void put(String binaryName, byte[] bytes) {
            definitions.put(binaryName, bytes);
        }

        Class<?> define(String name, byte[] bytes) {
            return defineClass(name, bytes, 0, bytes.length);
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            byte[] bytes = definitions.get(name);
            if (bytes == null) {
                throw new ClassNotFoundException(name);
            }
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    public static void main(String[] args) throws Exception {
        wrongBinaryName();
        duplicateDefinition();
        circularHierarchy();
        finalSuperclass();
        finalMethodOverride();
        nonInterfaceSuperinterface();
        System.out.println("Class derivation passed");
    }

    static void wrongBinaryName() {
        byte[] bytes = ClassFile.of().build(ClassDesc.of("ActualInternalName"), builder -> {});
        MemoryLoader loader = new MemoryLoader();
        try {
            loader.define("RequestedDifferentName", bytes);
            throw new AssertionError("wrong binary name succeeded");
        } catch (NoClassDefFoundError expected) {}
    }

    static void duplicateDefinition() {
        byte[] bytes = ClassFile.of().build(ClassDesc.of("DuplicateTarget"), builder -> {});
        MemoryLoader loader = new MemoryLoader();
        Class<?> first = loader.define("DuplicateTarget", bytes);
        if (first == null) throw new AssertionError("first define returned null");
        try {
            loader.define("DuplicateTarget", bytes);
            throw new AssertionError("duplicate definition succeeded");
        } catch (LinkageError expected) {}
    }

    static void circularHierarchy() {
        MemoryLoader superCycle = new MemoryLoader();
        superCycle.put("CycleA", ClassFile.of().build(ClassDesc.of("CycleA"),
                b -> b.withSuperclass(ClassDesc.of("CycleB"))));
        superCycle.put("CycleB", ClassFile.of().build(ClassDesc.of("CycleB"),
                b -> b.withSuperclass(ClassDesc.of("CycleA"))));
        try {
            Class.forName("CycleA", false, superCycle);
            throw new AssertionError("superclass cycle succeeded");
        } catch (ClassCircularityError expected) {
        } catch (ClassNotFoundException unexpected) {
            throw new AssertionError(unexpected);
        }

        MemoryLoader ifaceCycle = new MemoryLoader();
        ifaceCycle.put("IfaceA", ClassFile.of().build(ClassDesc.of("IfaceA"), b -> {
            b.withFlags(ClassFile.ACC_PUBLIC | ClassFile.ACC_INTERFACE | ClassFile.ACC_ABSTRACT);
            b.withInterfaceSymbols(ClassDesc.of("IfaceB"));
        }));
        ifaceCycle.put("IfaceB", ClassFile.of().build(ClassDesc.of("IfaceB"), b -> {
            b.withFlags(ClassFile.ACC_PUBLIC | ClassFile.ACC_INTERFACE | ClassFile.ACC_ABSTRACT);
            b.withInterfaceSymbols(ClassDesc.of("IfaceA"));
        }));
        try {
            Class.forName("IfaceA", false, ifaceCycle);
            throw new AssertionError("superinterface cycle succeeded");
        } catch (ClassCircularityError expected) {
        } catch (ClassNotFoundException unexpected) {
            throw new AssertionError(unexpected);
        }
    }

    static void finalSuperclass() {
        byte[] bytes = ClassFile.of().build(ClassDesc.of("ExtendsFinal"),
                b -> b.withSuperclass(ClassDesc.of("Test$FinalSuper")));
        try {
            MethodHandles.lookup().defineClass(bytes);
            throw new AssertionError("subclass of final class succeeded");
        } catch (IncompatibleClassChangeError expected) {
        } catch (IllegalAccessException unexpected) {
            throw new AssertionError(unexpected);
        }
    }

    static void finalMethodOverride() {
        byte[] bytes = ClassFile.of().build(ClassDesc.of("OverridesFinalMethod"), b -> {
            b.withSuperclass(ClassDesc.of("Test$BaseWithFinal"));
            b.withMethodBody("locked", MethodTypeDesc.of(CD_void), ClassFile.ACC_PUBLIC, CodeBuilder::return_);
        });
        try {
            Class<?> defined = MethodHandles.lookup().defineClass(bytes);
            defined.getDeclaredMethods();
            throw new AssertionError("override of final method succeeded");
        } catch (IncompatibleClassChangeError expected) {
        } catch (IllegalAccessException unexpected) {
            throw new AssertionError(unexpected);
        }
    }

    static void nonInterfaceSuperinterface() {
        byte[] implClass = ClassFile.of().build(ClassDesc.of("ImplementsClass"),
                b -> b.withInterfaceSymbols(ClassDesc.of("Test$OrdinaryClass")));
        try {
            MethodHandles.lookup().defineClass(implClass);
            throw new AssertionError("implementing non-interface class succeeded");
        } catch (IncompatibleClassChangeError expected) {
        } catch (IllegalAccessException unexpected) {
            throw new AssertionError(unexpected);
        }

        byte[] extIface = ClassFile.of().build(ClassDesc.of("ExtendsInterface"),
                b -> b.withSuperclass(ClassDesc.of("Test$OrdinaryInterface")));
        try {
            MethodHandles.lookup().defineClass(extIface);
            throw new AssertionError("extending interface as superclass succeeded");
        } catch (IncompatibleClassChangeError expected) {
        } catch (IllegalAccessException unexpected) {
            throw new AssertionError(unexpected);
        }
    }
}
