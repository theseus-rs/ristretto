import com.sun.source.tree.ClassTree;
import com.sun.source.tree.CompilationUnitTree;
import com.sun.source.tree.MethodTree;
import com.sun.source.util.JavacTask;
import com.sun.source.util.TreeScanner;
import java.net.URI;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import javax.lang.model.element.Element;
import javax.lang.model.element.TypeElement;
import javax.lang.model.util.Elements;
import javax.tools.JavaCompiler;
import javax.tools.JavaFileObject;
import javax.tools.SimpleJavaFileObject;
import javax.tools.ToolProvider;

public class Test {
    static final class MemSource extends SimpleJavaFileObject {
        private final String code;
        MemSource(String name, String code) {
            super(URI.create("string:///" + name + Kind.SOURCE.extension), Kind.SOURCE);
            this.code = code;
        }
        @Override public CharSequence getCharContent(boolean ignore) { return code; }
    }

    public static void main(String[] args) throws Exception {
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        String src = "package demo; public class Sample { public int sum(int a, int b) { return a + b; } }";
        JavacTask task = (JavacTask) compiler.getTask(
                null, null, null, Collections.emptyList(), null,
                Collections.singletonList(new MemSource("demo/Sample", src)));

        Iterable<? extends CompilationUnitTree> units = task.parse();
        List<String> found = new ArrayList<>();
        TreeScanner<Void, Void> scanner = new TreeScanner<>() {
            @Override public Void visitClass(ClassTree node, Void p) {
                found.add("C:" + node.getSimpleName());
                return super.visitClass(node, p);
            }
            @Override public Void visitMethod(MethodTree node, Void p) {
                found.add("M:" + node.getName());
                return super.visitMethod(node, p);
            }
        };
        for (CompilationUnitTree cu : units) {
            cu.accept(scanner, null);
        }
        Iterable<? extends Element> analyzed = task.analyze();
        Elements elements = task.getElements();
        TypeElement sampleEl = elements.getTypeElement("demo.Sample");
        System.out.println("TREES:" + found);
        System.out.println("ANALYZED_NONEMPTY:" + analyzed.iterator().hasNext()
                + "|QNAME:" + sampleEl.getQualifiedName());
    }
}
