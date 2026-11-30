import support.*;
public class Test {
    public static void main(String[] args) {
        // Same name, different return type -> legal at bytecode level
        byte[] ok = ClassBuilder.of("DiffRetMethods")
            .withMethod(9, "f", "()I", 1, 0, c -> c.iconst(1).ireturn())
            .withMethod(9, "f", "()J", 2, 0, c -> c.lconst(1L).lreturn()).build();
        if (new MemoryLoader().define("DiffRetMethods", ok).getDeclaredMethods().length != 2) throw new AssertionError();
        // Same name, same descriptor -> rejected
        byte[] dup = ClassBuilder.of("DupMethods")
            .withMethod(9, "f", "()I", 1, 0, c -> c.iconst(1).ireturn())
            .withMethod(9, "f", "()I", 1, 0, c -> c.iconst(2).ireturn()).build();
        try {
            new MemoryLoader().define("DupMethods", dup);
            throw new AssertionError("duplicate method accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.6 passed");
    }
}
