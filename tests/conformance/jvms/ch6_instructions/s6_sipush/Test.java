import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpSipush");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(0x11).u2(1000).ireturn());
        Class<?> cls = new MemoryLoader().define("OpSipush", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1000) throw new AssertionError("JVMS.6.SIPUSH expected 1000, got " + res);
        System.out.println("JVMS.6.SIPUSH passed");
    }
}
