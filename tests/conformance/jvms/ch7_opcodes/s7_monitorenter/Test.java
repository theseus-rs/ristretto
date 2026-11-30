import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpMONITORENTER");
        cb.withMethod(9, "run", "()I", 2, 1, c -> c.newObject("java/lang/Object").dup().invokespecial("java/lang/Object", "<init>", "()V").astore(0).aload(0).u1(0xC2).aload(0).u1(0xC3).iconst(1).ireturn());
        Class<?> cls = new MemoryLoader().define("OpMONITORENTER", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.7.MONITORENTER expected 1, got " + res);
        System.out.println("JVMS.7.MONITORENTER passed");
    }
}
