import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Dstore3").withMethod(9, "run", "()I", 2, 5, c -> c.dconst(8.0).u1(0x4A).u1(0x29).d2i().ireturn());
        if ((Integer) new MemoryLoader().define("Ch6Dstore3", cb.build()).getMethod("run").invoke(null) != 8) throw new AssertionError();
        System.out.println("JVMS.6.DSTORE_3 passed");
    }
}
