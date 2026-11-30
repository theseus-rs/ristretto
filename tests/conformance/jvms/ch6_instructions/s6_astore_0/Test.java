import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpASTORE_0");
        cb.withMethod(9, "run", "()I", 2, 1, c -> c.ldcString("wxyz").u1(75).u1(42).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpASTORE_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 4) throw new AssertionError("JVMS.6.ASTORE_0 expected 4, got " + res);
        System.out.println("JVMS.6.ASTORE_0 passed");
    }
}
