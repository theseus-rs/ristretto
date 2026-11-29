import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).anewarray("java/lang/String").dup().iconst(0).ldcString("abc").u1(0x53).iconst(0).aaload().invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpAASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 3) throw new AssertionError("JVMS.7.AASTORE expected 3, got " + res);
        System.out.println("JVMS.7.AASTORE passed");
    }
}
