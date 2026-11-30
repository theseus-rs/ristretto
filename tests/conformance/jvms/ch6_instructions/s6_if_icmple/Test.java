import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIF_ICMPLE");
        cb.withMethod(9, "run", "()I", 2, 0, c -> {
            CodeBuilder.Label hit = c.newLabel();
            c.sameFrames(hit);
            c.iconst(3).iconst(3).ifIcmple(hit).iconst(0).ireturn().label(hit).iconst(1).ireturn();
        });
        Class<?> cls = new MemoryLoader().define("OpIF_ICMPLE", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.IF_ICMPLE expected 1, got " + res);
        System.out.println("JVMS.6.IF_ICMPLE passed");
    }
}
