import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIOR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(0x0A).bipush(0x05).u1(0x80).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIOR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.7.IOR expected 15, got " + res);
        System.out.println("JVMS.7.IOR passed");
    }
}
