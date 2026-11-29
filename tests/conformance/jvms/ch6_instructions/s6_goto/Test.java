import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpGoto");
        cb.withMethod(9, "run", "()I", 1, 0, c -> {
            CodeBuilder.Label dead = c.newLabel();
            CodeBuilder.Label hit = c.newLabel();
            c.sameFrames(dead, hit);
            c.gotoLabel(hit).label(dead).iconst(0).ireturn().label(hit).iconst(1).ireturn();
        });
        Class<?> cls = new MemoryLoader().define("OpGoto", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.GOTO expected 1, got " + res);
        System.out.println("JVMS.6.GOTO passed");
    }
}
