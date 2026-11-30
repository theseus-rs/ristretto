import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpDload3").withMethod(9, "run", "()I", 2, 5, c -> c.dconst(9.0).u1(0x4A).u1(0x29).d2i().ireturn());
        if ((Integer) new MemoryLoader().define("OpDload3", cb.build()).getMethod("run").invoke(null) != 9) throw new AssertionError();
        System.out.println("JVMS.7.DLOAD_3 passed");
    }
}
