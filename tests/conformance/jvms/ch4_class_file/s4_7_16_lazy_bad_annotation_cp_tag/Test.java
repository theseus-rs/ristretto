import java.io.ByteArrayOutputStream;
import java.lang.annotation.AnnotationFormatError;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("BadAnnoClass")
                .version(52, 0)
                .withDefaultConstructor();
        // Add a CONSTANT_Integer CP entry and point RuntimeVisibleAnnotations type_index at it
        // (mismatched CP tag where CONSTANT_Utf8 is expected).
        int intIdx = cb.cp().integer(12345);
        ByteArrayOutputStream attr = new ByteArrayOutputStream();
        attr.write(0); attr.write(1); // num_annotations = 1
        attr.write((intIdx >> 8) & 0xFF); attr.write(intIdx & 0xFF); // type_index -> Integer CP entry
        attr.write(0); attr.write(0); // num_element_value_pairs = 0
        cb.withAttribute("RuntimeVisibleAnnotations", attr.toByteArray());
        byte[] bytes = cb.build();

        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader());
        Class<?> cls = loader.define("BadAnnoClass", bytes);
        System.out.println("DEFINED:" + cls.getName());
        try {
            cls.getAnnotations();
            System.out.println("GET_ANNOS:UNEXPECTED_OK");
        } catch (AnnotationFormatError e) {
            System.out.println("GET_ANNOS:AnnotationFormatError");
        } catch (Throwable t) {
            System.out.println("GET_ANNOS:" + t.getClass().getName());
        }
    }
}
