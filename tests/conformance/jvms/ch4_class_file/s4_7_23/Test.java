import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite bsm(MethodHandles.Lookup l, String name, MethodType type, String tag, int n) {
        return new ConstantCallSite(MethodHandles.constant(String.class, tag + ":" + n));
    }
    public int value;
    public static int count;

    public static CallSite handleArgument(MethodHandles.Lookup lookup, String name, MethodType siteType,
                                          MethodHandle target, MethodType expected) {
        if (!target.type().equals(expected)) throw new AssertionError(name + ": " + target.type());
        return new ConstantCallSite(MethodHandles.constant(MethodHandle.class, target));
    }

    static void addHandle(ClassBuilder cb, int bootstrap, String name, int kind, int member, String descriptor) {
        ClassBuilder.ConstantPool cp = cb.cp();
        int entry = cb.addBootstrapMethod(bootstrap, cp.methodHandle(kind, member), cp.methodType(descriptor));
        int site = cp.invokeDynamic(entry, name, "()Ljava/lang/invoke/MethodHandle;");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, name, "()Ljava/lang/invoke/MethodHandle;",
                1, 0, code -> code.invokedynamic(site).areturn());
    }

    static MethodHandle handle(Class<?> holder, String name) throws ReflectiveOperationException {
        return (MethodHandle) holder.getMethod(name).invoke(null);
    }

    static void verifyHandleArguments() throws Throwable {
        ClassBuilder cb = ClassBuilder.of("HandleArguments").majorVersion(52);
        ClassBuilder.ConstantPool cp = cb.cp();
        int bootstrap = cp.methodHandle(ClassBuilder.REF_invokeStatic, cp.methodRef("Test", "handleArgument",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;" +
                "Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int value = cp.fieldRef("Test", "value", "I");
        int countField = cp.fieldRef("Test", "count", "I");
        addHandle(cb, bootstrap, "read", ClassBuilder.REF_getField, value, "(LTest;)I");
        addHandle(cb, bootstrap, "write", ClassBuilder.REF_putField, value, "(LTest;I)V");
        addHandle(cb, bootstrap, "readStatic", ClassBuilder.REF_getStatic, countField, "()I");
        addHandle(cb, bootstrap, "writeStatic", ClassBuilder.REF_putStatic, countField, "(I)V");
        addHandle(cb, bootstrap, "construct", ClassBuilder.REF_newInvokeSpecial,
                cp.methodRef("Test", "<init>", "()V"), "()LTest;");
        addHandle(cb, bootstrap, "length", ClassBuilder.REF_invokeInterface,
                cp.interfaceMethodRef("java/lang/CharSequence", "length", "()I"), "(Ljava/lang/CharSequence;)I");
        addHandle(cb, bootstrap, "substring", ClassBuilder.REF_invokeVirtual,
                cp.methodRef("java/lang/String", "substring", "(I)Ljava/lang/String;"),
                "(Ljava/lang/String;I)Ljava/lang/String;");
        addHandle(cb, bootstrap, "max", ClassBuilder.REF_invokeStatic,
                cp.methodRef("java/lang/Math", "max", "(II)I"), "(II)I");
        Class<?> holder = new MemoryLoader().define("HandleArguments", cb.build());
        Test object = (Test) handle(holder, "construct").invokeExact();
        handle(holder, "write").invokeExact(object, 42);
        Checks.assertEquals(42, (int) handle(holder, "read").invokeExact(object), "instance field");
        handle(holder, "writeStatic").invokeExact(17);
        Checks.assertEquals(17, (int) handle(holder, "readStatic").invokeExact(), "static field");
        Checks.assertEquals(3, (int) handle(holder, "length").invokeExact((CharSequence) "abc"), "interface");
        Checks.assertEquals("bc", (String) handle(holder, "substring").invokeExact("abc", 1), "virtual");
        Checks.assertEquals(9, (int) handle(holder, "max").invokeExact(4, 9), "static");
    }

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("BsmAttrHolder").majorVersion(52);
        ClassBuilder.ConstantPool cp = cb.cp();
        int bsmRef = cp.methodRef("Test", "bsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;I)Ljava/lang/invoke/CallSite;");
        int bsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, bsmRef);
        int bsmIdx = cb.addBootstrapMethod(bsmMh, cp.string("ok"), cp.integer(7));
        int indy = cp.invokeDynamic(bsmIdx, "call", "()Ljava/lang/String;");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()Ljava/lang/String;", 2, 0,
            c -> c.invokedynamic(indy).areturn());
        Class<?> cls = new MemoryLoader().define("BsmAttrHolder", cb.build());
        String res = (String) cls.getMethod("run").invoke(null);
        if (!"ok:7".equals(res)) throw new AssertionError("BootstrapMethods: " + res);
        verifyHandleArguments();
        System.out.println("JVMS.4.7.23 passed");
    }
}
