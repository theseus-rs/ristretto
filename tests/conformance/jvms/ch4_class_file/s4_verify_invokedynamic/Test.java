import support.*;
public class Test {
    public static java.lang.invoke.CallSite bsm(java.lang.invoke.MethodHandles.Lookup l, String n, java.lang.invoke.MethodType mt) {
        return new java.lang.invoke.ConstantCallSite(java.lang.invoke.MethodHandles.identity(int.class));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_invokedynamic");
        int okMh = okCb.cp().methodHandle(ClassBuilder.REF_invokeStatic, okCb.cp().methodRef("Test", "bsm", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int okBsm = okCb.addBootstrapMethod(okMh);
        int okIndy = okCb.cp().invokeDynamic(okBsm, "id", "(I)I");
        okCb.withMethod(9, "ok", "()I", 1, 0, c -> { c.iconst(7).invokedynamic(okIndy).ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_invokedynamic", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==7)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_invokedynamic");
        int badMh = badCb.cp().methodHandle(ClassBuilder.REF_invokeStatic, badCb.cp().methodRef("Test", "bsm", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int badBsm = badCb.addBootstrapMethod(badMh);
        int badIndy = badCb.cp().invokeDynamic(badBsm, "id", "(I)I");
        badCb.withMethod(9, "bad", "()I", 1, 0, c -> { c.aconstNull().invokedynamic(badIndy).ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_invokedynamic", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.INVOKEDYNAMIC");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.VERIFY.INVOKEDYNAMIC passed");
    }
}
