import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] ok = ClassBuilder.of("ValidDep").withAttribute("Deprecated", new byte[0])
            .withMethod(9, "val", "()I", 1, 0, c -> c.iconst(5).ireturn()).build();
        if ((Integer) new MemoryLoader().define("ValidDep", ok).getMethod("val").invoke(null) != 5) throw new AssertionError();
        byte[] bad = ClassBuilder.of("BadDep").withAttribute("Deprecated", new byte[]{1}).build();
        try {
            new MemoryLoader().define("BadDep", bad);
            throw new AssertionError("non-zero Deprecated accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.7.15 passed");
    }
}
