import support.*;
public class Test {
    public static void main(String[] args) {
        // Valid 0-byte Synthetic attribute
        byte[] ok = ClassBuilder.of("ValidSynth").withAttribute("Synthetic", new byte[0]).build();
        if (!new MemoryLoader().define("ValidSynth", ok).isSynthetic()) throw new AssertionError("isSynthetic");
        // Non-zero-length Synthetic attribute -> ClassFormatError
        byte[] bad = ClassBuilder.of("BadSynth").withAttribute("Synthetic", new byte[]{0}).build();
        try {
            new MemoryLoader().define("BadSynth", bad);
            throw new AssertionError("non-zero Synthetic accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.7.8 passed");
    }
}
