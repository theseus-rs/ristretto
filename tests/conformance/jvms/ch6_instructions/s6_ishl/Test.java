import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpISHL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.iconst(3).iconst(2).u1(0x78).ireturn());
        Class<?> cls = new MemoryLoader().define("OpISHL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 12) throw new AssertionError("JVMS.6.ISHL expected 12, got " + res);
        System.out.println("JVMS.6.ISHL passed");
    }
}
