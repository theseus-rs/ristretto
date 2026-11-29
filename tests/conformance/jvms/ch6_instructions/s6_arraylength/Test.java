import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpArraylength");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.bipush(5).newarray(10).u1(0xBE).ireturn());
        Class<?> cls = new MemoryLoader().define("OpArraylength", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 5) throw new AssertionError("JVMS.6.ARRAYLENGTH expected 5, got " + res);
        System.out.println("JVMS.6.ARRAYLENGTH passed");
    }
}
