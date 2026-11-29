import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIMUL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(6).bipush(7).u1(0x68).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIMUL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 42) throw new AssertionError("JVMS.7.IMUL expected 42, got " + res);
        System.out.println("JVMS.7.IMUL passed");
    }
}
