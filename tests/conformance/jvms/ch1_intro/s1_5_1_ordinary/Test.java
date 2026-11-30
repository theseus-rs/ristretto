import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("Ordinary69").version(69, 0)
            .withMethod(9, "val", "()I", 1, 0, c -> c.bipush(69).ireturn()).build();
        Class<?> cls = new MemoryLoader().define("Ordinary69", bytes);
        if ((Integer) cls.getMethod("val").invoke(null) != 69) throw new AssertionError("ordinary 69.0");
        System.out.println("JVMS.1.5.1.ORDINARY passed");
    }
}
