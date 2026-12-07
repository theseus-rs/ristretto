import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.lang.annotation.Annotation;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.instrument.ClassDefinition;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    public @interface Label {
        String value();
    }

    public static class Subject {
        public void work(@Label("BEFORE_TAG") int x) {}
    }

    private static byte[] replaceUtf8(byte[] src, String oldStr, String newStr) {
        byte[] oldB = oldStr.getBytes(StandardCharsets.UTF_8);
        byte[] newB = newStr.getBytes(StandardCharsets.UTF_8);
        if (oldB.length != newB.length) throw new IllegalArgumentException("length mismatch");
        byte[] out = src.clone();
        outer:
        for (int i = 0; i <= out.length - oldB.length; i++) {
            for (int j = 0; j < oldB.length; j++) {
                if (out[i + j] != oldB[j]) continue outer;
            }
            System.arraycopy(newB, 0, out, i, newB.length);
        }
        return out;
    }

    private static String firstParamTag() throws Exception {
        Method m = Subject.class.getDeclaredMethod("work", int.class);
        Annotation[][] annos = m.getParameterAnnotations();
        return ((Label) annos[0][0]).value();
    }

    public static void main(String[] args) throws Exception {
        String before = firstParamTag();
        byte[] orig;
        try (InputStream in = Test.class.getResourceAsStream("Test$Subject.class")) {
            ByteArrayOutputStream bos = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) >= 0) bos.write(buf, 0, n);
            orig = bos.toByteArray();
        }
        byte[] updated = replaceUtf8(orig, "BEFORE_TAG", "AFTER__TAG");
        ParamAgent.inst.redefineClasses(new ClassDefinition(Subject.class, updated));
        String after = firstParamTag();
        System.out.println("BEFORE:" + before + "|AFTER:" + after);
    }
}
