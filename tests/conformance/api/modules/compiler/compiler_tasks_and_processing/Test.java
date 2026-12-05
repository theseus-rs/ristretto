import java.io.Writer;
import java.net.URI;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.stream.Stream;
import javax.annotation.processing.AbstractProcessor;
import javax.annotation.processing.RoundEnvironment;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.TypeElement;
import javax.tools.Diagnostic;
import javax.tools.DiagnosticCollector;
import javax.tools.JavaCompiler;
import javax.tools.JavaFileObject;
import javax.tools.SimpleJavaFileObject;
import javax.tools.StandardJavaFileManager;
import javax.tools.StandardLocation;
import javax.tools.ToolProvider;
import support.Checks;

public class Test {
    static JavaFileObject source(String name, String content) {
        return new SimpleJavaFileObject(URI.create("string:///example/" + name + ".java"), JavaFileObject.Kind.SOURCE) {
            public CharSequence getCharContent(boolean ignoreEncodingErrors) { return content; }
        };
    }

    static class Generator extends AbstractProcessor {
        boolean sawInput, sawGenerated, finished;
        public Set<String> getSupportedAnnotationTypes() { return Set.of("*"); }
        public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
        public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
            if (round.processingOver()) {
                finished = true;
            } else {
                for (var root : round.getRootElements()) {
                    String name = ((TypeElement) root).getQualifiedName().toString();
                    if (name.equals("example.Input")) {
                        sawInput = true;
                        try (Writer writer = processingEnv.getFiler().createSourceFile("example.Generated", root).openWriter()) {
                            writer.write("package example; class Generated { static int value() { return 37; } }");
                        } catch (java.io.IOException e) { throw new AssertionError(e); }
                    } else if (name.equals("example.Generated")) {
                        sawGenerated = true;
                    }
                }
            }
            return false;
        }
    }

    public static void main(String[] args) throws Exception {
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        Path out = Files.createTempDirectory("compiler-task");
        DiagnosticCollector<JavaFileObject> messages = new DiagnosticCollector<>();
        try (StandardJavaFileManager files = compiler.getStandardFileManager(messages, Locale.ROOT, StandardCharsets.UTF_8)) {
            files.setLocationFromPaths(StandardLocation.CLASS_OUTPUT, List.of(out));
            files.setLocationFromPaths(StandardLocation.SOURCE_OUTPUT, List.of(out));
            JavaFileObject input = source("Input", "package example; public class Input { public static int value() { return Generated.value() + 5; } }");
            JavaCompiler.CompilationTask task = compiler.getTask(null, files, messages, List.of("--release", "8"), null, List.of(input));
            Generator processor = new Generator();
            task.setProcessors(List.of(processor));
            Checks.assertTrue(task.call(), "compile generated source " + messages.getDiagnostics());
            Checks.assertTrue(processor.sawInput && processor.sawGenerated && processor.finished, "three processing rounds");
            byte[] bytes = Files.readAllBytes(out.resolve("example/Generated.class"));
            Checks.assertEquals(52, (bytes[6] & 255) * 256 + (bytes[7] & 255), "Java 8 class file");
            try (URLClassLoader loader = new URLClassLoader(new URL[]{out.toUri().toURL()})) {
                Object value = loader.loadClass("example.Input").getMethod("value").invoke(null);
                Checks.assertEquals(Integer.valueOf(42), value, "generated code result");
            }

            JavaFileObject broken = source("Broken", "package example;\nclass Broken { int value() { return false; } }");
            var failed = compiler.getTask(null, files, messages, List.of("-proc:none"), null, List.of(broken));
            Checks.assertFalse(failed.call(), "type error");
            Diagnostic<?> error = messages.getDiagnostics().stream()
                .filter(d -> d.getKind() == Diagnostic.Kind.ERROR).findFirst().orElseThrow();
            Checks.assertEquals(2L, error.getLineNumber(), "type error line");
            Checks.assertEquals(broken.toUri(), ((JavaFileObject) error.getSource()).toUri(), "type error source");
        } finally {
            try (Stream<Path> files = Files.walk(out)) {
                for (Path file : (Iterable<Path>) files.sorted(Comparator.reverseOrder())::iterator) {
                    Files.delete(file);
                }
            }
        }
        System.out.println("compiler tasks and processing passed");
    }
}
