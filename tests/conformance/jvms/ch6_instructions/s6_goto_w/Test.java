import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6GotoW").withMethod(9, "run", "()I", 1, 0, c -> {
            CodeBuilder.Label dead = c.newLabel(), hit = c.newLabel();
            c.sameFrames(dead, hit);
            c.gotoW(hit).label(dead).iconst(0).ireturn().label(hit).iconst(1).ireturn();
        });
        if ((Integer) new MemoryLoader().define("Ch6GotoW", cb.build()).getMethod("run").invoke(null) != 1) throw new AssertionError();
        System.out.println("JVMS.6.GOTO_W passed");
    }
}
