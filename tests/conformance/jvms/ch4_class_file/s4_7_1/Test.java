import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("CustomAttrClass")
            .withAttribute("XCustomVendorAttribute", new byte[]{1, 2, 3, 4, 5})
            .withMethod(9, "val", "()I", 1, 0, c -> c.bipush(42).ireturn()).build();
        Class<?> cls = new MemoryLoader().define("CustomAttrClass", bytes);
        if ((Integer) cls.getMethod("val").invoke(null) != 42) throw new AssertionError();
        System.out.println("JVMS.4.7.1 passed");
    }
}
