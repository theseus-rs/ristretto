import java.io.InputStream;
import java.lang.classfile.*;
import java.lang.classfile.instruction.InvokeInstruction;
import support.Checks;

public class Test {
    public static final int SAMPLE_CONST = 42;
    public static String greet(String who) {
        return "hi " + who;
    }

    public static void main(String[] args) throws Exception {
        byte[] bytes;
        try (InputStream in = Test.class.getResourceAsStream("Test.class")) {
            bytes = Checks.readAllBytes(in);
        }
        ClassModel cm = ClassFile.of().parse(bytes);
        Checks.assertEquals(cm.thisClass().asInternalName(), "Test", "thisClass");
        Checks.assertTrue(cm.majorVersion() >= 69, "Java 25 major version >= 69");
        Checks.assertTrue(cm.fields().stream().anyMatch(f -> f.fieldName().equalsString("SAMPLE_CONST")), "field found");

        MethodModel greetMethod = cm.methods().stream()
            .filter(m -> m.methodName().equalsString("greet"))
            .findFirst()
            .orElseThrow(AssertionError::new);
        CodeModel code = greetMethod.code().orElseThrow(AssertionError::new);
        long instrCount = code.elementList().stream().filter(e -> e instanceof Instruction).count();
        Checks.assertTrue(instrCount > 0, "greet has instructions");
        Checks.assertTrue(cm.constantPool().size() > 10, "constant pool populated");

        System.out.println("API.CLASSFILE.PARSE_AND_INSPECT passed");
    }
}
