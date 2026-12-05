import java.io.PrintWriter;
import java.io.StringWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.spi.ToolProvider;
import java.util.stream.Stream;
import java.util.jar.JarFile;
import support.Checks;

public class Test {
    static String run(String name, String... arguments) {
        ToolProvider provider = ToolProvider.findFirst(name).orElseThrow();
        Checks.assertEquals(name, provider.name(), "provider name");
        StringWriter out = new StringWriter();
        StringWriter err = new StringWriter();
        int exit = provider.run(new PrintWriter(out), new PrintWriter(err), arguments);
        Checks.assertEquals(0, exit, name + " diagnostics: " + err + " " + out);
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        Path temp = Files.createTempDirectory("tool-providers");
        try {
            Path classes = Files.createDirectory(temp.resolve("classes"));
            Path source = temp.resolve("DriverUser.java");
            Files.writeString(source, "package demo; public class DriverUser { public java.sql.Driver driver() { return null; } }");
            run("javac", "--release", "11", "-d", classes.toString(), source.toString());
            Path archive = temp.resolve("tools-demo.jar");
            run("jar", "--create", "--file", archive.toString(), "-C", classes.toString(), "demo");
            String entries = run("jar", "--list", "--file", archive.toString());
            Checks.assertTrue(entries.contains("demo/DriverUser.class"), "jar lists packaged class");
            try (JarFile jar = new JarFile(archive.toFile())) {
                Checks.assertTrue(jar.getManifest() != null, "jar writes the default manifest");
            }
            String api = run("javap", "-public", "-classpath", archive.toString(), "demo.DriverUser");
            Checks.assertTrue(api.contains("public java.sql.Driver driver();"), "javap resolves return type in archive");
            String dependencies = run("jdeps", "-s", archive.toString());
            Checks.assertTrue(dependencies.contains("java.base") && dependencies.contains("java.sql"),
                    "jdeps resolves module dependencies: " + dependencies);
        } finally {
            try (Stream<Path> paths = Files.walk(temp)) {
                for (Path path : paths.sorted(java.util.Comparator.reverseOrder()).toArray(Path[]::new))
                    Files.delete(path);
            }
        }
        System.out.println("API.MODULES.JDK_TOOL_PROVIDERS passed");
    }
}
