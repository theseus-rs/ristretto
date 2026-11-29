import support.*;
public class Test {
    public static int sf;
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpGETSTATIC");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.bipush(61).putstatic("Test", "sf", "I").getstatic("Test", "sf", "I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpGETSTATIC", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 61) throw new AssertionError("JVMS.7.GETSTATIC expected 61, got " + res);
        System.out.println("JVMS.7.GETSTATIC passed");
    }
}
