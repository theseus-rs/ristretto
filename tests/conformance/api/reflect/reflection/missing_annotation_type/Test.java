import java.io.ByteArrayOutputStream;
import java.lang.annotation.Annotation;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.reflect.Method;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    public @interface ContainerAnno {
        Class<?>[] value();
    }

    public static void main(String[] args) throws Exception {
        // Class carrying a RuntimeVisibleAnnotations entry pointing to a nonexistent annotation type.
        ClassBuilder cb = ClassBuilder.of("AnnotatedWithMissing").withDefaultConstructor();
        ByteArrayOutputStream rva = new ByteArrayOutputStream();
        ClassBuilder.writeU2(rva, 1); // num_annotations = 1
        ClassBuilder.writeU2(rva, cb.cp().utf8("LMissingRuntimeAnno;"));
        ClassBuilder.writeU2(rva, 0); // num_element_value_pairs = 0
        cb.withAttribute("RuntimeVisibleAnnotations", rva.toByteArray());

        MemoryLoader loader = new MemoryLoader();
        Class<?> cls = loader.define("AnnotatedWithMissing", cb.build());
        Annotation[] annos = cls.getAnnotations();
        System.out.println("MISSING_ANNO_LEN:" + annos.length);
        Method[] methods = cls.getDeclaredMethods();
        System.out.println("METHODS_LEN:" + methods.length);
    }
}
