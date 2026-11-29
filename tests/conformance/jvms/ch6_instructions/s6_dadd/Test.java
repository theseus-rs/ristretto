import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDADD");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(10.0d).dconst(3.0d).u1(0x63).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDADD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 13) throw new AssertionError("JVMS.6.DADD expected 13, got " + res);
        System.out.println("JVMS.6.DADD passed");
    }
}
