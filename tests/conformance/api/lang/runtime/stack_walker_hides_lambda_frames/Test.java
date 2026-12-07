import java.util.List;
import java.util.function.Supplier;
import java.util.stream.Collectors;

public class Test {
    public static void main(String[] args) {
        Supplier<List<String>> walkDefault = () -> StackWalker.getInstance()
                .walk(s -> s.map(StackWalker.StackFrame::getClassName).collect(Collectors.toList()));
        List<String> frames = walkDefault.get();
        boolean hasLambda = frames.stream().anyMatch(n -> n.contains("$$Lambda"));
        System.out.println("DEF_HAS_LAMBDA:" + hasLambda);
    }
}
