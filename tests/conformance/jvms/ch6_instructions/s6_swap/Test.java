import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Swap").withMethod(9, "run", "()I", 2, 0, c -> c.bipush(10).bipush(3).swap().isub().ireturn());
        if ((Integer) new MemoryLoader().define("Ch6Swap", cb.build()).getMethod("run").invoke(null) != -7) throw new AssertionError();
        System.out.println("JVMS.6.SWAP passed");
    }
}
