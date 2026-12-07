import java.util.Hashtable;
import java.util.Properties;
import javax.naming.CompositeName;
import javax.naming.CompoundName;
import javax.naming.Context;
import javax.naming.InitialContext;
import javax.naming.Name;
import javax.naming.NameParser;
import javax.naming.NamingEnumeration;
import javax.naming.NamingException;
import javax.naming.directory.BasicAttributes;
import javax.naming.ldap.LdapName;
import javax.naming.ldap.Rdn;
import javax.naming.spi.InitialContextFactory;

public class Test {
    public static final class MemFactory implements InitialContextFactory {
        @Override
        public Context getInitialContext(Hashtable<?, ?> env) throws NamingException {
            return new MemContext();
        }
    }

    static final class MemContext extends InitialContext {
        private final Hashtable<String, Object> store = new Hashtable<String, Object>();
        MemContext() throws NamingException {
            super(true);
        }
        @Override public void bind(String name, Object obj) { store.put(name, obj); }
        @Override public Object lookup(String name) throws NamingException {
            if (!store.containsKey(name)) throw new NamingException("missing:" + name);
            return store.get(name);
        }
        @Override public void unbind(String name) { store.remove(name); }
        @Override public NameParser getNameParser(String name) { return null; }
        @Override public NamingEnumeration<javax.naming.NameClassPair> list(String name) { return null; }
    }

    public static void main(String[] args) throws Exception {
        CompositeName comp = new CompositeName("a/b/c");
        System.out.println("COMP:" + comp.size() + "|" + comp.get(1) + "|" + comp.getSuffix(1));

        Properties syntax = new Properties();
        syntax.setProperty("jndi.syntax.direction", "right_to_left");
        syntax.setProperty("jndi.syntax.separator", ".");
        CompoundName cn = new CompoundName("host.example.com", syntax);
        System.out.println("COMPOUND:" + cn.size() + "|" + cn.get(0) + "|" + cn.get(2));

        LdapName dn = new LdapName("cn=Alice\\, Smith,ou=Eng,dc=example,dc=org");
        System.out.println("LDAP_SIZE:" + dn.size() + "|RDN_VAL:" + dn.getRdn(3).getValue() + "|ESC:" + Rdn.escapeValue("a,b+c"));

        BasicAttributes attrs = new BasicAttributes(true);
        attrs.put("mail", "alice@example.org");
        System.out.println("ATTR:" + attrs.get("MAIL").get());

        Hashtable<String, String> env = new Hashtable<String, String>();
        env.put(Context.INITIAL_CONTEXT_FACTORY, MemFactory.class.getName());
        InitialContext ctx = new InitialContext(env);
        ctx.bind("svc/db", "jdbc:mem:test");
        System.out.println("CTX:" + ctx.lookup("svc/db"));
    }
}
