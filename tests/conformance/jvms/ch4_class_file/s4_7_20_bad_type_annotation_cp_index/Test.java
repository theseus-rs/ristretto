import java.lang.annotation.AnnotationFormatError;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        // RuntimeVisibleTypeAnnotations attribute with out-of-range type_index (0x7FFF) for class extends target.
        ClassBuilder cb = ClassBuilder.of("BadTypeAnno")
                .withDefaultConstructor();
        byte[] badTypeAnno = new byte[] {
            0, 1,          // num_annotations = 1
            0x10,          // target_type = 0x10 (CLASS_EXTENDS)
            (byte) 0xFF, (byte) 0xFF, // supertype_index = 65535 (superclass)
            0,             // type_path.path_length = 0
            0x7F, (byte) 0xFF, // type_index = 32767 (out of bounds CP index)
            0, 0           // num_element_value_pairs = 0
        };
        cb.withAttribute("RuntimeVisibleTypeAnnotations", badTypeAnno);

        MemoryLoader loader = new MemoryLoader();
        Class<?> cls = loader.define("BadTypeAnno", cb.build());
        try {
            cls.getAnnotatedSuperclass().getAnnotations();
            System.out.println("UNEXPECTED_OK");
        } catch (AnnotationFormatError e) {
            System.out.println("CAUGHT:AnnotationFormatError");
        } catch (Throwable t) {
            System.out.println("CAUGHT:" + t.getClass().getName());
        }
    }
}
