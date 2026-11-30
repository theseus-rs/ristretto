import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIREM");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(-23).bipush(5).u1(0x70).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIREM", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -3) throw new AssertionError("JVMS.6.IREM expected -3, got " + res);
        System.out.println("JVMS.6.IREM passed");
    }
}
