import java.beans.BeanInfo;
import java.beans.Introspector;
import java.beans.PropertyDescriptor;

public class Test {
    public static class Base {
        public Object getItem() { return "base"; }
    }

    public static class Sub extends Base {
        @Override
        public String getItem() { return "sub"; }
    }

    public static void main(String[] args) throws Exception {
        BeanInfo info = Introspector.getBeanInfo(Sub.class, Object.class);
        for (PropertyDescriptor pd : info.getPropertyDescriptors()) {
            if ("item".equals(pd.getName())) {
                System.out.println("PROP:" + pd.getName()
                        + "|TYPE:" + pd.getPropertyType().getSimpleName()
                        + "|DECL:" + pd.getReadMethod().getDeclaringClass().getSimpleName()
                        + "|BOUND:" + pd.isBound());
            }
        }
    }
}
