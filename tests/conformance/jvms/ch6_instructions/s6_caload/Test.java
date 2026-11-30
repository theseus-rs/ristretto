import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpCALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(5).dup().iconst(0).bipush(65).castore().iconst(0).u1(0x34).ireturn());
        Class<?> cls = new MemoryLoader().define("OpCALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 65) throw new AssertionError("JVMS.6.CALOAD expected 65, got " + res);
        System.out.println("JVMS.6.CALOAD passed");
    }
}
