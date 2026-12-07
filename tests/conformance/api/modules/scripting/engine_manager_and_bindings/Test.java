import java.io.Reader;
import java.util.Collections;
import java.util.List;
import javax.script.AbstractScriptEngine;
import javax.script.Bindings;
import javax.script.ScriptContext;
import javax.script.ScriptEngine;
import javax.script.ScriptEngineFactory;
import javax.script.ScriptEngineManager;
import javax.script.SimpleBindings;
import javax.script.SimpleScriptContext;

public class Test {
    static final class MiniAddFactory implements ScriptEngineFactory {
        @Override public String getEngineName() { return "mini-add"; }
        @Override public String getEngineVersion() { return "1.0"; }
        @Override public List<String> getExtensions() { return Collections.singletonList("madd"); }
        @Override public List<String> getMimeTypes() { return Collections.singletonList("text/x-madd"); }
        @Override public List<String> getNames() { return Collections.singletonList("mini-add"); }
        @Override public String getLanguageName() { return "mini-add"; }
        @Override public String getLanguageVersion() { return "1.0"; }
        @Override public Object getParameter(String key) { return null; }
        @Override public String getMethodCallSyntax(String obj, String m, String... args) { return ""; }
        @Override public String getOutputStatement(String toDisplay) { return toDisplay; }
        @Override public String getProgram(String... statements) { return ""; }
        @Override public ScriptEngine getScriptEngine() {
            return new AbstractScriptEngine() {
                @Override
                public Object eval(String script, ScriptContext ctx) {
                    String[] parts = script.trim().split("\\+");
                    int sum = 0;
                    for (String p : parts) {
                        String t = p.trim();
                        Object v = ctx.getAttribute(t);
                        sum += (v instanceof Number) ? ((Number) v).intValue() : Integer.parseInt(t);
                    }
                    return Integer.valueOf(sum);
                }
                @Override public Object eval(Reader reader, ScriptContext ctx) { return Integer.valueOf(0); }
                @Override public Bindings createBindings() { return new SimpleBindings(); }
                @Override public ScriptEngineFactory getFactory() { return MiniAddFactory.this; }
            };
        }
    }

    public static void main(String[] args) throws Exception {
        ScriptEngineManager mgr = new ScriptEngineManager();
        mgr.registerEngineName("mini-add", new MiniAddFactory());
        mgr.put("globalBias", Integer.valueOf(10));

        ScriptEngine engine = mgr.getEngineByName("mini-add");
        SimpleScriptContext ctx = new SimpleScriptContext();
        Bindings local = new SimpleBindings();
        local.put("x", Integer.valueOf(15));
        ctx.setBindings(local, ScriptContext.ENGINE_SCOPE);
        ctx.setBindings(mgr.getBindings(), ScriptContext.GLOBAL_SCOPE);

        Object result = engine.eval("x + globalBias + 17", ctx);
        System.out.println("EVAL:" + result + "|LANG:" + engine.getFactory().getLanguageName());
    }
}
