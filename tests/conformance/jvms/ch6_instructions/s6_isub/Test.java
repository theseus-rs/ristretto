import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpISUB");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(30).bipush(12).u1(0x64).ireturn());
        Class<?> cls = new MemoryLoader().define("OpISUB", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 18) throw new AssertionError("JVMS.6.ISUB expected 18, got " + res);
        System.out.println("JVMS.6.ISUB passed");
    }
}
