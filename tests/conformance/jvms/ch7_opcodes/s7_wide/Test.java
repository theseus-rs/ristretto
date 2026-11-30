import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpWide").withMethod(9, "run", "()I", 1, 300,
            c -> c.bipush(41).u1(0xC4).u1(0x36).u2(290).u1(0xC4).u1(0x84).u2(290).u2(1).u1(0xC4).u1(0x15).u2(290).ireturn());
        if ((Integer) new MemoryLoader().define("OpWide", cb.build()).getMethod("run").invoke(null) != 42) throw new AssertionError();
        System.out.println("JVMS.7.WIDE passed");
    }
}
