import support.*;
public class Test {
    public static void main(String[] args) {
        StringBuilder p255 = new StringBuilder("(");
        for (int i = 0; i < 255; i++) p255.append('I');
        p255.append(")V");
        // Static method with 255 int params -> legal
        byte[] ok = ClassBuilder.of("Params255Static")
            .withMethod(9, "ok", p255.toString(), 0, 255, c -> c.returnVoid()).build();
        new MemoryLoader().define("Params255Static", ok);
        // Instance method with 255 int params (+1 implicit this = 256) -> ClassFormatError
        byte[] bad = ClassBuilder.of("Params256Inst")
            .withMethod(ClassBuilder.ACC_PUBLIC, "bad", p255.toString(), 0, 256, c -> c.returnVoid()).build();
        try {
            new MemoryLoader().define("Params256Inst", bad);
            throw new AssertionError("256 parameter units accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.11.PARAMETERS passed");
    }
}
