import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIDIV");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(-23).bipush(5).u1(0x6C).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIDIV", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -4) throw new AssertionError("JVMS.6.IDIV expected -4, got " + res);
        System.out.println("JVMS.6.IDIV passed");
    }
}
