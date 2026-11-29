import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpBipush");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(0x10).u1(0xFE).ireturn());
        Class<?> cls = new MemoryLoader().define("OpBipush", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -2) throw new AssertionError("JVMS.7.BIPUSH expected -2, got " + res);
        System.out.println("JVMS.7.BIPUSH passed");
    }
}
