import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDup");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.bipush(15).u1(0x59).iadd().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDup", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 30) throw new AssertionError("JVMS.6.DUP expected 30, got " + res);
        System.out.println("JVMS.6.DUP passed");
    }
}
