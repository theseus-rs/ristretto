import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpISHR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(-16).iconst(2).u1(0x7A).ireturn());
        Class<?> cls = new MemoryLoader().define("OpISHR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -4) throw new AssertionError("JVMS.7.ISHR expected -4, got " + res);
        System.out.println("JVMS.7.ISHR passed");
    }
}
