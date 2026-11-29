import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpASTORE_2");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.ldcString("wxyz").u1(77).u1(44).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpASTORE_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 4) throw new AssertionError("JVMS.7.ASTORE_2 expected 4, got " + res);
        System.out.println("JVMS.7.ASTORE_2 passed");
    }
}
