import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // SourceDebugExtension > 65535 bytes is legal because its length is u4 (independent of CONSTANT_Utf8 u2 limit).
        byte[] sde = new byte[70000];
        java.util.Arrays.fill(sde, (byte) 'S');
        byte[] bytes = ClassBuilder.of("BigSde")
            .withAttribute("SourceDebugExtension", sde)
            .withMethod(9, "ok", "()I", 1, 0, c -> c.iconst(1).ireturn()).build();
        Class<?> cls = new MemoryLoader().define("BigSde", bytes);
        if ((Integer) cls.getMethod("ok").invoke(null) != 1) throw new AssertionError();
        System.out.println("JVMS.4.7.11 passed");
    }
}
