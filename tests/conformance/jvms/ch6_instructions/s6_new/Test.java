import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpNew");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.newObject("java/lang/Object").dup().invokespecial("java/lang/Object", "<init>", "()V").pop().iconst(1).ireturn());
        Class<?> cls = new MemoryLoader().define("OpNew", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.NEW expected 1, got " + res);
        System.out.println("JVMS.6.NEW passed");
    }
}
