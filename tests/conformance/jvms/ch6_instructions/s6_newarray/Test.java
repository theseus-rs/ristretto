import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpNewarray");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.bipush(7).newarray(10).arraylength().ireturn());
        Class<?> cls = new MemoryLoader().define("OpNewarray", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 7) throw new AssertionError("JVMS.6.NEWARRAY expected 7, got " + res);
        System.out.println("JVMS.6.NEWARRAY passed");
    }
}
