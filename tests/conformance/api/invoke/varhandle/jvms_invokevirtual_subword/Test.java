import java.lang.classfile.ClassFile;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.VarHandle;

public class Test {
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        booleanStores(lookup);
        staticSubwordMethodHandleStores(lookup);
        SubwordAtomics.check(lookup);
        System.out.println("Subword VarHandle invokevirtual passed");
    }
    static boolean staticBool;
    static byte staticByte;
    static short staticShort;
    static char staticChar;

    static void staticSubwordMethodHandleStores(MethodHandles.Lookup lookup) throws Throwable {
        ClassDesc owner = Test.class.describeConstable().get();
        ClassDesc mh = ConstantDescs.CD_MethodHandle;
        int flags = ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC;
        byte[] bytes = ClassFile.of().build(ClassDesc.of("StaticSubwordStores"), builder -> {
            for (var entry : new Object[][]{
                {"Bool", "staticBool", ConstantDescs.CD_boolean},
                {"Byte", "staticByte", ConstantDescs.CD_byte},
                {"Short", "staticShort", ConstantDescs.CD_short},
                {"Char", "staticChar", ConstantDescs.CD_char},
            }) {
                String suffix = (String) entry[0];
                String field = (String) entry[1];
                ClassDesc fieldType = (ClassDesc) entry[2];
                builder.withMethodBody("put" + suffix, MethodTypeDesc.of(ConstantDescs.CD_void, mh, ConstantDescs.CD_int), flags,
                        code -> code.aload(0).iload(1)
                                .invokevirtual(mh, "invokeExact", MethodTypeDesc.of(ConstantDescs.CD_void, fieldType))
                                .return_());
                builder.withMethodBody("get" + suffix, MethodTypeDesc.of(ConstantDescs.CD_int), flags,
                        code -> code.getstatic(owner, field, fieldType).ireturn());
            }
        });
        Class<?> caller = lookup.defineClass(bytes);
        MethodType putType = MethodType.methodType(void.class, MethodHandle.class, int.class);
        MethodType getType = MethodType.methodType(int.class);

        MethodHandle putBool = lookup.findStatic(caller, "putBool", putType);
        MethodHandle getBool = lookup.findStatic(caller, "getBool", getType);
        MethodHandle boolSetter = lookup.findStaticSetter(Test.class, "staticBool", boolean.class);
        for (int value : new int[]{2, 3, -1, -2}) {
            putBool.invokeExact(boolSetter, value);
            if ((int) getBool.invokeExact() != (value & 1)) {
                throw new AssertionError("static boolean MethodHandle store " + value);
            }
        }

        MethodHandle putByte = lookup.findStatic(caller, "putByte", putType);
        MethodHandle getByte = lookup.findStatic(caller, "getByte", getType);
        MethodHandle byteSetter = lookup.findStaticSetter(Test.class, "staticByte", byte.class);
        putByte.invokeExact(byteSetter, 0x12ff);
        if ((int) getByte.invokeExact() != -1) {
            throw new AssertionError("static byte MethodHandle store");
        }

        MethodHandle putShort = lookup.findStatic(caller, "putShort", putType);
        MethodHandle getShort = lookup.findStatic(caller, "getShort", getType);
        MethodHandle shortSetter = lookup.findStaticSetter(Test.class, "staticShort", short.class);
        putShort.invokeExact(shortSetter, 0x1_8001);
        if ((int) getShort.invokeExact() != -32767) {
            throw new AssertionError("static short MethodHandle store");
        }

        MethodHandle putChar = lookup.findStatic(caller, "putChar", putType);
        MethodHandle getChar = lookup.findStatic(caller, "getChar", getType);
        MethodHandle charSetter = lookup.findStaticSetter(Test.class, "staticChar", char.class);
        putChar.invokeExact(charSetter, -1);
        if ((int) getChar.invokeExact() != 0xffff) {
            throw new AssertionError("static char MethodHandle store");
        }
    }

    static void booleanStores(MethodHandles.Lookup lookup) throws Throwable {
        var booleans = ConstantDescs.CD_boolean.arrayType();
        var vh = ConstantDescs.CD_VarHandle;
        var signature = MethodTypeDesc.of(ConstantDescs.CD_int, vh, booleans, ConstantDescs.CD_int);
        var setType = MethodTypeDesc.of(ConstantDescs.CD_void, booleans, ConstantDescs.CD_int, ConstantDescs.CD_boolean);
        byte[] bytes = ClassFile.of().build(ClassDesc.of("BooleanArrayStore"), builder ->
                builder.withMethodBody("store", signature, ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                        code -> code.aload(0).aload(1).iconst_0().iload(2).invokevirtual(vh, "set", setType)
                                .aload(1).iconst_0().baload().ireturn()));
        MethodHandle store = lookup.findStatic(lookup.defineClass(bytes), "store",
                MethodType.methodType(int.class, VarHandle.class, boolean[].class, int.class));
        VarHandle handle = MethodHandles.arrayElementVarHandle(boolean[].class);
        boolean[] values = new boolean[1];
        for (int value : new int[] {2, 3, -1, -2}) {
            if ((int) store.invokeExact(handle, values, value) != (value & 1)) throw new AssertionError("boolean array store " + value);
        }
    }

}
