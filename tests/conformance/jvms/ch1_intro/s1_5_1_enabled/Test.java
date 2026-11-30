import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("Preview69Ok").version(69, 65535)
            .withMethod(9, "val", "()I", 1, 0, c -> c.bipush(25).ireturn()).build();
        Class<?> cls = new MemoryLoader().define("Preview69Ok", bytes);
        if ((Integer) cls.getMethod("val").invoke(null) != 25) throw new AssertionError("preview exec");
        System.out.println("JVMS.1.5.1.ENABLED passed");
    }
}
