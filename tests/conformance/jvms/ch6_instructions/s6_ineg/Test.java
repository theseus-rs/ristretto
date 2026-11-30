import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpINEG");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(42).u1(0x74).ireturn());
        Class<?> cls = new MemoryLoader().define("OpINEG", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -42) throw new AssertionError("JVMS.6.INEG expected -42, got " + res);
        System.out.println("JVMS.6.INEG passed");
    }
}
