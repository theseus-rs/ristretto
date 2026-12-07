import javax.script.Invocable;
import javax.script.ScriptEngine;
import javax.script.ScriptEngineManager;

public class Test {
    public static void main(String[] args) throws Exception {
        ScriptEngineManager mgr = new ScriptEngineManager();
        ScriptEngine engine = mgr.getEngineByName("nashorn");
        if (engine == null) {
            throw new AssertionError("nashorn engine not found");
        }
        engine.put("base", Integer.valueOf(10));
        Object sum = engine.eval("function add(a, b) { return a + b + base; } add(12, 20);");
        System.out.println("EVAL:" + ((Number) sum).intValue());
        Object inv = ((Invocable) engine).invokeFunction("add", Integer.valueOf(3), Integer.valueOf(4));
        System.out.println("INV:" + ((Number) inv).intValue());
    }
}
