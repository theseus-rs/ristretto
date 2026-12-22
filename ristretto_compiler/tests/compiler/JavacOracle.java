import java.io.*;
import java.net.URI;
import java.nio.file.*;
import java.util.*;
import javax.tools.*;
import static java.nio.charset.StandardCharsets.UTF_8;

/**
 * Single-JVM batched OpenJDK javac oracle using {@link ToolProvider#getSystemJavaCompiler()}.
 * Verifies hundreds or thousands of positive/negative Java fixtures in memory with zero per-case
 * subprocess overhead and zero temporary classfile I/O.
 */
final class JavacOracle {
    static final class MemSource extends SimpleJavaFileObject {
        private final String code;
        MemSource(String relPath, String code) {
            super(URI.create("string:///" + relPath.replace('\\', '/')), Kind.SOURCE);
            this.code = code;
        }
        @Override public CharSequence getCharContent(boolean ignoreEncodingErrors) {
            return code;
        }
    }

    static final class SinkClass extends SimpleJavaFileObject {
        SinkClass(String className, Kind kind) {
            super(URI.create("mem:///" + className.replace('.', '/') + kind.extension), kind);
        }
        @Override public OutputStream openOutputStream() {
            return OutputStream.nullOutputStream();
        }
    }

    static final class MemFileManager extends ForwardingJavaFileManager<StandardJavaFileManager> {
        MemFileManager(StandardJavaFileManager fm) {
            super(fm);
        }
        @Override public JavaFileObject getJavaFileForOutput(
                Location location, String className, JavaFileObject.Kind kind, FileObject sibling) {
            return new SinkClass(className, kind);
        }
    }

    static String readText(DataInputStream in) throws IOException {
        byte[] b = new byte[in.readInt()];
        in.readFully(b);
        return new String(b, UTF_8);
    }

    public static void main(String[] args) throws Exception {
        JavaCompiler javac = ToolProvider.getSystemJavaCompiler();
        if (javac == null) {
            throw new IllegalStateException("System JavaCompiler unavailable");
        }
        Path batch = Path.of(args[0]);
        int accepted = 0, rejected = 0, failures = 0;
        try (var std = javac.getStandardFileManager(null, null, UTF_8);
             var fm = new MemFileManager(std);
             var in = new DataInputStream(new BufferedInputStream(Files.newInputStream(batch)))) {
            int count = in.readInt();
            for (int i = 0; i < count; i++) {
                String id = readText(in);
                int flagCount = in.readInt();
                List<String> flags = new ArrayList<>(flagCount);
                for (int f = 0; f < flagCount; f++) flags.add(readText(in));
                int fileCount = in.readInt();
                List<JavaFileObject> units = new ArrayList<>(fileCount);
                for (int u = 0; u < fileCount; u++) {
                    String path = readText(in);
                    String src = readText(in);
                    units.add(new MemSource(path, src));
                }
                boolean expectAccept = in.readBoolean();
                var diags = new DiagnosticCollector<JavaFileObject>();
                boolean ok = Boolean.TRUE.equals(
                        javac.getTask(Writer.nullWriter(), fm, diags, flags, null, units).call());
                if (ok) accepted++; else rejected++;
                if (ok != expectAccept) {
                    failures++;
                    System.err.printf(
                            "[%s] javac oracle mismatch: expected accept=%s, actual=%s%n",
                            id, expectAccept, ok);
                    for (var d : diags.getDiagnostics()) {
                        if (d.getKind() == Diagnostic.Kind.ERROR) {
                            System.err.println("  " + d.getMessage(Locale.ROOT));
                        }
                    }
                }
            }
            if (in.read() != -1) throw new IOException("trailing batch bytes");
        }
        System.out.printf("Oracle verified %d cases (%d accepted, %d rejected)%n",
                accepted + rejected, accepted, rejected);
        if (failures != 0) {
            throw new AssertionError(failures + " javac oracle mismatches");
        }
    }
}
