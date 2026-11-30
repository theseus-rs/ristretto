import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIADD");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(10).bipush(20).u1(0x60).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIADD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 30) throw new AssertionError("JVMS.7.IADD expected 30, got " + res);
        System.out.println("JVMS.7.IADD passed");
    }
}
