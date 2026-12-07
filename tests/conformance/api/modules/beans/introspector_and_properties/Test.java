import java.beans.BeanInfo;
import java.beans.Introspector;
import java.beans.PropertyChangeEvent;
import java.beans.PropertyChangeListener;
import java.beans.PropertyChangeSupport;
import java.beans.PropertyDescriptor;
import java.beans.PropertyEditor;
import java.beans.PropertyEditorManager;
import java.beans.PropertyVetoException;
import java.beans.VetoableChangeListener;
import java.beans.VetoableChangeSupport;
import java.util.Arrays;
import java.util.TreeSet;

public class Test {
    public static class SampleBean {
        private String name = "init";
        private int count = 1;
        private boolean active = true;

        public String getName() { return name; }
        public void setName(String name) { this.name = name; }
        public int getCount() { return count; }
        public void setCount(int count) { this.count = count; }
        public boolean isActive() { return active; }
        public void setActive(boolean active) { this.active = active; }
    }

    public static void main(String[] args) throws Exception {
        BeanInfo info = Introspector.getBeanInfo(SampleBean.class, Object.class);
        TreeSet<String> propNames = new TreeSet<String>();
        for (PropertyDescriptor pd : info.getPropertyDescriptors()) {
            propNames.add(pd.getName() + ":" + pd.getPropertyType().getSimpleName());
        }
        System.out.println("PROPS:" + propNames);

        SampleBean bean = new SampleBean();
        for (PropertyDescriptor pd : info.getPropertyDescriptors()) {
            if ("name".equals(pd.getName())) {
                pd.getWriteMethod().invoke(bean, "updated");
            }
        }
        System.out.println("UPDATED_NAME:" + bean.getName());

        final StringBuilder log = new StringBuilder();
        PropertyChangeSupport pcs = new PropertyChangeSupport(bean);
        pcs.addPropertyChangeListener("count", new PropertyChangeListener() {
            @Override
            public void propertyChange(PropertyChangeEvent evt) {
                log.append(evt.getPropertyName()).append(":").append(evt.getOldValue()).append("->").append(evt.getNewValue());
            }
        });
        pcs.firePropertyChange("count", 1, 2);
        System.out.println("PCS:" + log);

        VetoableChangeSupport vcs = new VetoableChangeSupport(bean);
        vcs.addVetoableChangeListener(new VetoableChangeListener() {
            @Override
            public void vetoableChange(PropertyChangeEvent evt) throws PropertyVetoException {
                if (Integer.valueOf(-1).equals(evt.getNewValue())) {
                    throw new PropertyVetoException("negative", evt);
                }
            }
        });
        try {
            vcs.fireVetoableChange("count", 2, -1);
            System.out.println("VETO:UNEXPECTED_OK");
        } catch (PropertyVetoException e) {
            System.out.println("VETO:" + e.getMessage());
        }

        PropertyEditor intEd = PropertyEditorManager.findEditor(int.class);
        intEd.setAsText("42");
        System.out.println("EDITOR:" + intEd.getValue() + "|" + Arrays.asList("a", "b").size());
    }
}
