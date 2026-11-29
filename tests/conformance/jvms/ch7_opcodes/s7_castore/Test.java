import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpCASTORE");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(5).dup().iconst(0).bipush(66).u1(0x55).iconst(0).caload().ireturn());
        Class<?> cls = new MemoryLoader().define("OpCASTORE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 66) throw new AssertionError("JVMS.7.CASTORE expected 66, got " + res);
        System.out.println("JVMS.7.CASTORE passed");
    }
}
