import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAnewarray");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.bipush(6).anewarray("java/lang/String").arraylength().ireturn());
        Class<?> cls = new MemoryLoader().define("OpAnewarray", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 6) throw new AssertionError("JVMS.6.ANEWARRAY expected 6, got " + res);
        System.out.println("JVMS.6.ANEWARRAY passed");
    }
}
