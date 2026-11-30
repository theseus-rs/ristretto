import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpSwap").withMethod(9, "run", "()I", 2, 0, c -> c.bipush(10).bipush(3).u1(0x5F).isub().ireturn());
        if ((Integer) new MemoryLoader().define("OpSwap", cb.build()).getMethod("run").invoke(null) != -7) throw new AssertionError();
        System.out.println("JVMS.7.SWAP passed");
    }
}
