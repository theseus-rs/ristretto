import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) {
        // Code attribute with exception handler_pc outside code_length -> ClassFormatError
        ClassBuilder cb = ClassBuilder.of("BadHandlerPc");
        ClassBuilder.Member m = cb.addMethod(9, "m", "()V");
        ByteArrayOutputStream codeAttr = new ByteArrayOutputStream();
        ClassBuilder.writeU2(codeAttr, 1); // max_stack
        ClassBuilder.writeU2(codeAttr, 0); // max_locals
        ClassBuilder.writeU4(codeAttr, 1); // code_length = 1
        codeAttr.write(0xB1); // return
        ClassBuilder.writeU2(codeAttr, 1); // exception_table_length = 1
        ClassBuilder.writeU2(codeAttr, 0); // start_pc
        ClassBuilder.writeU2(codeAttr, 1); // end_pc
        ClassBuilder.writeU2(codeAttr, 99); // handler_pc out of bounds!
        ClassBuilder.writeU2(codeAttr, 0); // catch_type
        ClassBuilder.writeU2(codeAttr, 0); // attributes_count
        m.attributes.add(new ClassBuilder.Attribute(cb.cp().utf8("Code"), codeAttr.toByteArray()));
        try {
            new MemoryLoader().define("BadHandlerPc", cb.build());
            throw new AssertionError("out-of-bounds handler_pc accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.7.3 passed");
    }
}
