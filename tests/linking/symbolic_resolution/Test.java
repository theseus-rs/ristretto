import java.lang.classfile.*;
import java.lang.constant.*;
import java.lang.invoke.*;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;
import static java.lang.constant.ConstantDescs.*;

public class Test {
    public static class FieldHost {
        public static int present = 5;
        public int inst = 9;
    }

    public static class MethodHost {
        public static int present() { return 11; }
    }

    public interface SampleInterface {
        int ping();
    }

    public static class SampleImpl implements SampleInterface {
        @Override
        public int ping() { return 1; }

        @Override
        public String toString() { return "sample-impl"; }
    }

    static int staticInitCount;

    public static class LazyStaticTarget {
        public static int value = 123;

        static {
            staticInitCount++;
        }

        public static int read() {
            return value;
        }
    }

    static final AtomicInteger bootstrapCalls = new AtomicInteger();
    static final CountDownLatch bootstrapEntered = new CountDownLatch(2);
    static final CountDownLatch bootstrapRelease = new CountDownLatch(1);

    public static CallSite concurrentBsm(MethodHandles.Lookup lookup, String name, MethodType type)
            throws InterruptedException {
        int id = bootstrapCalls.incrementAndGet();
        bootstrapEntered.countDown();
        bootstrapRelease.await();
        return new ConstantCallSite(MethodHandles.constant(int.class, id));
    }

    public static void main(String[] args) throws Throwable {
        if (foreign.Visible.anchor() != 7) throw new AssertionError("anchor");
        inaccessibleClass();
        arrayElementResolution();
        absentField();
        absentClassMethod();
        interfaceObjectMethod();
        absentInterfaceMethod();
        methodTypeResolution();
        methodHandleNoInit();
        concurrentBootstrap();
        System.out.println("Symbolic resolution passed");
    }

    static void inaccessibleClass() throws Throwable {
        ClassDesc hidden = ClassDesc.of("foreign.PackageHidden");
        byte[] bytes = ClassFile.of().build(ClassDesc.of("InaccessibleRef"), b -> {
            b.withMethodBody("loadClass", MethodTypeDesc.of(CD_Class),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.ldc(hidden).areturn());
            b.withMethodBody("newInstance", MethodTypeDesc.of(CD_Object),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.new_(hidden).pop().aconst_null().areturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        try {
            Class<?> ignored = (Class<?>) lookup.findStatic(cls, "loadClass", MethodType.methodType(Class.class)).invokeExact();
            throw new AssertionError("ldc of inaccessible class succeeded: " + ignored);
        } catch (IllegalAccessError expected) {}
        try {
            Object ignored = (Object) lookup.findStatic(cls, "newInstance", MethodType.methodType(Object.class)).invokeExact();
            throw new AssertionError("new of inaccessible class succeeded: " + ignored);
        } catch (IllegalAccessError expected) {}
    }

    static void arrayElementResolution() throws Throwable {
        ClassDesc missingElem = ClassDesc.of("MissingArrayElementType");
        ClassDesc hiddenElem = ClassDesc.of("foreign.PackageHidden");
        byte[] bytes = ClassFile.of().build(ClassDesc.of("ArrayElemRef"), b -> {
            b.withMethodBody("missingArray", MethodTypeDesc.of(CD_Object),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.iconst_1().anewarray(missingElem).areturn());
            b.withMethodBody("missingMulti", MethodTypeDesc.of(CD_Object),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.iconst_1().iconst_1().multianewarray(missingElem.arrayType(2), 2).areturn());
            b.withMethodBody("hiddenArray", MethodTypeDesc.of(CD_Object),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.iconst_1().anewarray(hiddenElem).areturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        try {
            Object ignored = (Object) lookup.findStatic(cls, "missingArray", MethodType.methodType(Object.class)).invokeExact();
            throw new AssertionError("anewarray of missing class succeeded: " + ignored);
        } catch (NoClassDefFoundError expected) {}
        try {
            Object ignored = (Object) lookup.findStatic(cls, "missingMulti", MethodType.methodType(Object.class)).invokeExact();
            throw new AssertionError("multianewarray of missing class succeeded: " + ignored);
        } catch (NoClassDefFoundError expected) {}
        try {
            Object ignored = (Object) lookup.findStatic(cls, "hiddenArray", MethodType.methodType(Object.class)).invokeExact();
            throw new AssertionError("anewarray of inaccessible class succeeded: " + ignored);
        } catch (IllegalAccessError expected) {}
    }

    static void absentField() throws Throwable {
        ClassDesc host = ClassDesc.of("Test$FieldHost");
        byte[] bytes = ClassFile.of().build(ClassDesc.of("AbsentFieldCaller"), b -> {
            b.withMethodBody("missingStatic", MethodTypeDesc.of(CD_int),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.getstatic(host, "noSuchStatic", CD_int).ireturn());
            b.withMethodBody("wrongDescriptor", MethodTypeDesc.of(CD_long),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.getstatic(host, "present", CD_long).lreturn());
            b.withMethodBody("missingInstance", MethodTypeDesc.of(CD_int, host),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.aload(0).getfield(host, "noSuchInst", CD_int).ireturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        try {
            int ignored = (int) lookup.findStatic(cls, "missingStatic", MethodType.methodType(int.class)).invokeExact();
            throw new AssertionError("missing static field succeeded: " + ignored);
        } catch (NoSuchFieldError expected) {}
        try {
            long ignored = (long) lookup.findStatic(cls, "wrongDescriptor", MethodType.methodType(long.class)).invokeExact();
            throw new AssertionError("wrong field descriptor succeeded: " + ignored);
        } catch (NoSuchFieldError expected) {}
        try {
            int ignored = (int) lookup.findStatic(cls, "missingInstance", MethodType.methodType(int.class, FieldHost.class))
                    .invokeExact(new FieldHost());
            throw new AssertionError("missing instance field succeeded: " + ignored);
        } catch (NoSuchFieldError expected) {}
    }

    static void absentClassMethod() throws Throwable {
        ClassDesc host = ClassDesc.of("Test$MethodHost");
        byte[] bytes = ClassFile.of().build(ClassDesc.of("AbsentMethodCaller"), b -> {
            b.withMethodBody("missingStatic", MethodTypeDesc.of(CD_void),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.invokestatic(host, "noSuchMethod", MethodTypeDesc.of(CD_void)).return_());
            b.withMethodBody("wrongDescriptor", MethodTypeDesc.of(CD_long),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.invokestatic(host, "present", MethodTypeDesc.of(CD_long)).lreturn());
            b.withMethodBody("missingVirtual", MethodTypeDesc.of(CD_void, host),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.aload(0).invokevirtual(host, "absentVirtual", MethodTypeDesc.of(CD_void)).return_());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        try {
            lookup.findStatic(cls, "missingStatic", MethodType.methodType(void.class)).invokeExact();
            throw new AssertionError("missing static method succeeded");
        } catch (NoSuchMethodError expected) {}
        try {
            long ignored = (long) lookup.findStatic(cls, "wrongDescriptor", MethodType.methodType(long.class)).invokeExact();
            throw new AssertionError("wrong method descriptor succeeded: " + ignored);
        } catch (NoSuchMethodError expected) {}
        try {
            lookup.findStatic(cls, "missingVirtual", MethodType.methodType(void.class, MethodHost.class))
                    .invokeExact(new MethodHost());
            throw new AssertionError("missing virtual method succeeded");
        } catch (NoSuchMethodError expected) {}
    }

    static void interfaceObjectMethod() throws Throwable {
        ClassDesc iface = ClassDesc.of("Test$SampleInterface");
        byte[] bytes = ClassFile.of().build(ClassDesc.of("InterfaceObjectCaller"), b -> {
            b.withMethodBody("callToString", MethodTypeDesc.of(CD_String, iface),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.aload(0).invokeinterface(iface, "toString", MethodTypeDesc.of(CD_String)).areturn());
            b.withMethodBody("callClone", MethodTypeDesc.of(CD_Object, iface),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.aload(0).invokeinterface(iface, "clone", MethodTypeDesc.of(CD_Object)).areturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        String result = (String) lookup.findStatic(cls, "callToString",
                MethodType.methodType(String.class, SampleInterface.class)).invokeExact((SampleInterface) new SampleImpl());
        if (!"sample-impl".equals(result)) {
            throw new AssertionError("interface Object.toString returned: " + result);
        }
        try {
            Object ignored = (Object) lookup.findStatic(cls, "callClone", MethodType.methodType(Object.class, SampleInterface.class))
                    .invokeExact((SampleInterface) new SampleImpl());
            throw new AssertionError("protected Object.clone resolved through interface: " + ignored);
        } catch (NoSuchMethodError expected) {}
    }

    static void absentInterfaceMethod() throws Throwable {
        ClassDesc iface = ClassDesc.of("Test$SampleInterface");
        byte[] bytes = ClassFile.of().build(ClassDesc.of("AbsentInterfaceCaller"), b ->
            b.withMethodBody("callAbsent", MethodTypeDesc.of(CD_void, iface),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.aload(0).invokeinterface(iface, "noSuchInterfaceMethod", MethodTypeDesc.of(CD_void)).return_()));
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        try {
            lookup.findStatic(cls, "callAbsent", MethodType.methodType(void.class, SampleInterface.class))
                    .invokeExact((SampleInterface) new SampleImpl());
            throw new AssertionError("absent interface method succeeded");
        } catch (NoSuchMethodError expected) {}
    }

    static void methodTypeResolution() throws Throwable {
        ClassDesc missing = ClassDesc.of("MissingMethodTypeParam");
        ClassDesc hidden = ClassDesc.of("foreign.PackageHidden");
        MethodTypeDesc validDesc = MethodTypeDesc.of(CD_String, ClassDesc.of("Test$FieldHost"), CD_int);
        MethodTypeDesc missingDesc = MethodTypeDesc.of(CD_void, missing);
        MethodTypeDesc hiddenDesc = MethodTypeDesc.of(hidden);
        byte[] bytes = ClassFile.of().build(ClassDesc.of("MethodTypeLdc"), b -> {
            b.withMethodBody("valid", MethodTypeDesc.of(CD_MethodType),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.ldc(validDesc).areturn());
            b.withMethodBody("missing", MethodTypeDesc.of(CD_MethodType),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.ldc(missingDesc).areturn());
            b.withMethodBody("hidden", MethodTypeDesc.of(CD_MethodType),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.ldc(hiddenDesc).areturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        MethodType expected = MethodType.methodType(String.class, FieldHost.class, int.class);
        MethodType actual = (MethodType) lookup.findStatic(cls, "valid", MethodType.methodType(MethodType.class))
                .invokeExact();
        if (!expected.equals(actual)) {
            throw new AssertionError("MethodType constant mismatch: " + actual);
        }
        try {
            MethodType ignored = (MethodType) lookup.findStatic(cls, "missing", MethodType.methodType(MethodType.class)).invokeExact();
            throw new AssertionError("MethodType with missing param resolved: " + ignored);
        } catch (NoClassDefFoundError expectedErr) {}
        try {
            MethodType ignored = (MethodType) lookup.findStatic(cls, "hidden", MethodType.methodType(MethodType.class)).invokeExact();
            throw new AssertionError("MethodType with inaccessible return resolved: " + ignored);
        } catch (IllegalAccessError expectedErr) {}
    }

    static void methodHandleNoInit() throws Throwable {
        ClassDesc target = ClassDesc.of("Test$LazyStaticTarget");
        DirectMethodHandleDesc getStatic = MethodHandleDesc.ofField(
                DirectMethodHandleDesc.Kind.STATIC_GETTER, target, "value", CD_int);
        DirectMethodHandleDesc invokeStatic = MethodHandleDesc.ofMethod(
                DirectMethodHandleDesc.Kind.STATIC, target, "read", MethodTypeDesc.of(CD_int));
        byte[] bytes = ClassFile.of().build(ClassDesc.of("MethodHandleNoInit"), b -> {
            b.withMethodBody("getHandle", MethodTypeDesc.of(CD_MethodHandle),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.ldc(getStatic).areturn());
            b.withMethodBody("callHandle", MethodTypeDesc.of(CD_MethodHandle),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.ldc(invokeStatic).areturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        MethodHandle getter = (MethodHandle) lookup.findStatic(cls, "getHandle",
                MethodType.methodType(MethodHandle.class)).invokeExact();
        MethodHandle invoker = (MethodHandle) lookup.findStatic(cls, "callHandle",
                MethodType.methodType(MethodHandle.class)).invokeExact();
        if (staticInitCount != 0) {
            throw new AssertionError("resolving static MethodHandle constants initialized class: " + staticInitCount);
        }
        if ((int) getter.invokeExact() != 123 || staticInitCount != 1 || (int) invoker.invokeExact() != 123) {
            throw new AssertionError("invoking static MethodHandle did not initialize class properly");
        }
    }

    static void concurrentBootstrap() throws Throwable {
        DirectMethodHandleDesc bsm = ofCallsiteBootstrap(ClassDesc.of("Test"), "concurrentBsm", CD_CallSite);
        DynamicCallSiteDesc site = DynamicCallSiteDesc.of(bsm, "race", MethodTypeDesc.of(CD_int));
        byte[] bytes = ClassFile.of().build(ClassDesc.of("ConcurrentIndy"), b ->
            b.withMethodBody("invoke", MethodTypeDesc.of(CD_int),
                    ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                    c -> c.invokedynamic(site).ireturn()));
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        MethodHandle invoke = lookup.findStatic(cls, "invoke", MethodType.methodType(int.class));

        int[] results = new int[2];
        Throwable[] errors = new Throwable[2];
        Thread t1 = new Thread(() -> {
            try { results[0] = (int) invoke.invokeExact(); } catch (Throwable t) { errors[0] = t; }
        });
        Thread t2 = new Thread(() -> {
            try { results[1] = (int) invoke.invokeExact(); } catch (Throwable t) { errors[1] = t; }
        });
        t1.start();
        t2.start();
        bootstrapEntered.await();
        bootstrapRelease.countDown();
        t1.join();
        t2.join();
        if (errors[0] != null) throw errors[0];
        if (errors[1] != null) throw errors[1];
        int settled = (int) invoke.invokeExact();
        if (results[0] != results[1] || results[0] != settled || (settled != 1 && settled != 2)) {
            throw new AssertionError("concurrent bootstrap did not converge to one published site: "
                    + results[0] + ", " + results[1] + ", " + settled);
        }
        if (bootstrapCalls.get() != 2) {
            throw new AssertionError("expected 2 racing bootstrap invocations, got " + bootstrapCalls.get());
        }
    }
}
