import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIXOR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(0x0F).bipush(0x09).u1(0x82).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIXOR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 6) throw new AssertionError("JVMS.7.IXOR expected 6, got " + res);
        System.out.println("JVMS.7.IXOR passed");
    }
}
