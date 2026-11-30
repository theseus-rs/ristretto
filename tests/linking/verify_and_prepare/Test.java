import java.lang.classfile.*;
import java.lang.classfile.attribute.ConstantValueAttribute;
import java.lang.constant.*;
import java.lang.invoke.*;
import java.lang.reflect.Field;
import sun.misc.Unsafe;
import static java.lang.constant.ConstantDescs.*;

public class Test {
    static int brokenInits;
    static int verifiedSideEffects;
    static int preparedInits;

    public static void main(String[] args) throws Throwable {
        lazyLinkageError();
        bytecodeVerification();
        preparationDefaults();
        System.out.println("Verify and prepare passed");
    }

    static void lazyLinkageError() throws Throwable {
        ClassDesc owner = ClassDesc.of("LazyLinkage");
        ClassDesc test = ClassDesc.of("Test");
        ClassDesc missing = ClassDesc.of("DoesNotExistLinkageTarget");
        int flags = ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC;
        byte[] bytes = ClassFile.of().build(owner, b -> {
            b.withMethodBody("healthy", MethodTypeDesc.of(CD_int), flags,
                    code -> code.bipush(7).ireturn());
            b.withMethodBody("broken", MethodTypeDesc.of(CD_Object), flags,
                    code -> code.new_(missing).dup()
                            .invokespecial(missing, "<init>", MethodTypeDesc.of(CD_void))
                            .areturn());
            b.withMethodBody("<clinit>", MethodTypeDesc.of(CD_void), ClassFile.ACC_STATIC,
                    code -> code.getstatic(test, "brokenInits", CD_int)
                            .iconst_1().iadd()
                            .putstatic(test, "brokenInits", CD_int).return_());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> cls = lookup.defineClass(bytes);
        // Healthy method executes and initializes the class without failing on broken().
        int ok = (int) lookup.findStatic(cls, "healthy", MethodType.methodType(int.class)).invokeExact();
        if (ok != 7 || brokenInits != 1) {
            throw new AssertionError("healthy method failed: " + ok + " inits=" + brokenInits);
        }
        MethodHandle broken = lookup.findStatic(cls, "broken", MethodType.methodType(Object.class));
        try {
            Object unexpected = (Object) broken.invokeExact();
            throw new AssertionError("broken method returned " + unexpected);
        } catch (NoClassDefFoundError expected) {}
    }

    static void bytecodeVerification() throws Throwable {
        ClassDesc owner = ClassDesc.of("InvalidBytecode");
        ClassDesc test = ClassDesc.of("Test");
        int flags = ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC;
        // Method declares Object return but pushes int and executes areturn.
        byte[] bytes = ClassFile.of().build(owner, b -> {
            b.withMethodBody("<clinit>", MethodTypeDesc.of(CD_void), ClassFile.ACC_STATIC,
                    code -> code.getstatic(test, "verifiedSideEffects", CD_int)
                            .iconst_1().iadd()
                            .putstatic(test, "verifiedSideEffects", CD_int).return_());
            b.withMethodBody("bad", MethodTypeDesc.of(CD_Object), flags,
                    code -> code.getstatic(test, "verifiedSideEffects", CD_int)
                            .iconst_1().iadd()
                            .putstatic(test, "verifiedSideEffects", CD_int)
                            .iconst_1().areturn());
        });
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        try {
            Class<?> cls = lookup.defineClass(bytes);
            Object unexpected = (Object) lookup.findStatic(cls, "bad", MethodType.methodType(Object.class)).invokeExact();
            throw new AssertionError("invalid bytecode executed: " + unexpected);
        } catch (VerifyError expected) {}
        if (verifiedSideEffects != 0) {
            throw new AssertionError("unverified class executed side effects: " + verifiedSideEffects);
        }
    }

    static void preparationDefaults() throws Throwable {
        ClassDesc owner = ClassDesc.of("PreparedDefaults");
        ClassDesc test = ClassDesc.of("Test");
        int statics = ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC;
        int consts = statics | ClassFile.ACC_FINAL;
        byte[] bytes = ClassFile.of().build(owner, b -> {
            b.withField("rawInt", CD_int, statics);
            b.withField("rawLong", CD_long, statics);
            b.withField("rawDouble", CD_double, statics);
            b.withField("rawRef", CD_String, statics);
            b.withField("constInt", CD_int, f -> f.withFlags(consts).with(ConstantValueAttribute.of(9876)));
            b.withField("constStr", CD_String, f -> f.withFlags(consts).with(ConstantValueAttribute.of("cv")));
            b.withMethodBody("<clinit>", MethodTypeDesc.of(CD_void), ClassFile.ACC_STATIC, code -> code
                    .sipush(55).putstatic(owner, "rawInt", CD_int)
                    .ldc(99L).putstatic(owner, "rawLong", CD_long)
                    .ldc(2.5d).putstatic(owner, "rawDouble", CD_double)
                    .ldc("init").putstatic(owner, "rawRef", CD_String)
                    .getstatic(test, "preparedInits", CD_int).iconst_1().iadd()
                    .putstatic(test, "preparedInits", CD_int)
                    .return_());
        });
        Class<?> cls = MethodHandles.lookup().defineClass(bytes);
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        Unsafe unsafe = (Unsafe) unsafeField.get(null);

        Field rawInt = cls.getDeclaredField("rawInt");
        Field rawLong = cls.getDeclaredField("rawLong");
        Field rawDouble = cls.getDeclaredField("rawDouble");
        Field rawRef = cls.getDeclaredField("rawRef");
        Field constInt = cls.getDeclaredField("constInt");
        Field constStr = cls.getDeclaredField("constStr");

        // Before initialization, non-constant static fields have default values.
        if (unsafe.getInt(unsafe.staticFieldBase(rawInt), unsafe.staticFieldOffset(rawInt)) != 0
                || unsafe.getLong(unsafe.staticFieldBase(rawLong), unsafe.staticFieldOffset(rawLong)) != 0L
                || Double.doubleToRawLongBits(unsafe.getDouble(unsafe.staticFieldBase(rawDouble), unsafe.staticFieldOffset(rawDouble))) != 0L
                || unsafe.getObject(unsafe.staticFieldBase(rawRef), unsafe.staticFieldOffset(rawRef)) != null
                || preparedInits != 0) {
            throw new AssertionError("prepared static fields did not contain default values");
        }

        // Trigger initialization and verify both ConstantValue and <clinit> assignments.
        if (constInt.getInt(null) != 9876 || !"cv".equals(constStr.get(null))
                || rawInt.getInt(null) != 55 || rawLong.getLong(null) != 99L
                || rawDouble.getDouble(null) != 2.5d || !"init".equals(rawRef.get(null))
                || preparedInits != 1) {
            throw new AssertionError("initialized static field values mismatch");
        }
    }
}
