import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpASTORE_3");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.ldcString("wxyz").u1(78).u1(45).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpASTORE_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 4) throw new AssertionError("JVMS.6.ASTORE_3 expected 4, got " + res);
        System.out.println("JVMS.6.ASTORE_3 passed");
    }
}
