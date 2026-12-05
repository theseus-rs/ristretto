import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite argBsm(MethodHandles.Lookup l, String name, MethodType type, String s, int i, Class<?> c) {
        return new ConstantCallSite(MethodHandles.constant(String.class, name + ":" + s + ":" + i + ":" + c.getSimpleName()));
    }
    public interface IntValue { int value(); }

    public static class Cell implements IntValue {
        public int field;
        public static long shared;
        public Cell(int value) { field = value; }
        public int value() { return field; }
        public int plus(int n) { return field + n; }
        public static int twice(int n) { return n * 2; }
    }

    private static int bootstraps;

    public static CallSite handles(MethodHandles.Lookup lookup, String name, MethodType type,
                                   MethodHandle... arguments) throws Throwable {
        bootstraps++;
        Cell cell = (Cell) arguments[0].invokeExact(7);
        if (cell.field != 7) throw new AssertionError("constructor bootstrap argument");
        arguments[1].invokeExact(cell, 13);
        arguments[3].invokeExact(29L);
        int field = (int) arguments[2].invokeExact(cell);
        long shared = (long) arguments[4].invokeExact();
        int viaInterface = (int) arguments[5].invokeExact((IntValue) cell);
        int viaVirtual = (int) arguments[6].invokeExact(cell, 2);
        int viaStatic = (int) arguments[7].invokeExact(field);
        if (field != 13 || shared != 29 || viaInterface != 13 || viaVirtual != 15 || viaStatic != 26) {
            throw new AssertionError("bootstrap direct handle results");
        }
        return new ConstantCallSite(MethodHandles.constant(int.class, viaStatic));
    }

    static void checkHandleArguments() throws Throwable {
        ClassBuilder cb = ClassBuilder.of("BsmHandleArgs");
        ClassBuilder.ConstantPool cp = cb.cp();
        String cell = "Test$Cell";
        int field = cp.fieldRef(cell, "field", "I");
        int shared = cp.fieldRef(cell, "shared", "J");
        int target = cp.methodRef("Test", "handles",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;"
                        + "[Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/CallSite;");
        int bootstrap = cb.addBootstrapMethod(cp.methodHandle(ClassBuilder.REF_invokeStatic, target),
                cp.methodHandle(ClassBuilder.REF_newInvokeSpecial, cp.methodRef(cell, "<init>", "(I)V")),
                cp.methodHandle(ClassBuilder.REF_putField, field),
                cp.methodHandle(ClassBuilder.REF_getField, field),
                cp.methodHandle(ClassBuilder.REF_putStatic, shared),
                cp.methodHandle(ClassBuilder.REF_getStatic, shared),
                cp.methodHandle(ClassBuilder.REF_invokeInterface, cp.interfaceMethodRef("Test$IntValue", "value", "()I")),
                cp.methodHandle(ClassBuilder.REF_invokeVirtual, cp.methodRef(cell, "plus", "(I)I")),
                cp.methodHandle(ClassBuilder.REF_invokeStatic, cp.methodRef(cell, "twice", "(I)I")));
        int invoke = cp.invokeDynamic(bootstrap, "read", "()I");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "read", "()I", 1, 0,
                code -> code.invokedynamic(invoke).ireturn());
        Class<?> cls = new MemoryLoader().define("BsmHandleArgs", cb.build());
        java.lang.reflect.Method read = cls.getMethod("read");
        if (!read.invoke(null).equals(26) || !read.invoke(null).equals(26) || bootstraps != 1) {
            throw new AssertionError("call site did not cache its resolved bootstrap arguments");
        }
    }

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("BsmStaticArgs");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "argBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;ILjava/lang/Class;)Ljava/lang/invoke/CallSite;"));
        int bsm = cb.addBootstrapMethod(mh, cb.cp().string("val"), cb.cp().integer(99), cb.cp().classInfo("java/lang/String"));
        int indy = cb.cp().invokeDynamic(bsm, "tag", "()Ljava/lang/String;");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()Ljava/lang/String;", 1, 0,
            c -> c.invokedynamic(indy).areturn());
        Class<?> cls = new MemoryLoader().define("BsmStaticArgs", cb.build());
        String res = (String) cls.getMethod("run").invoke(null);
        if (!"tag:val:99:String".equals(res)) throw new AssertionError("static args: " + res);
        checkHandleArguments();
        System.out.println("JVMS.5.4.3.6.ARGUMENTS passed");
    }
}
