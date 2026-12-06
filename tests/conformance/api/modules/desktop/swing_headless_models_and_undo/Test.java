import java.awt.event.ActionEvent;
import javax.swing.AbstractAction;
import javax.swing.ActionMap;
import javax.swing.InputMap;
import javax.swing.KeyStroke;
import javax.swing.table.DefaultTableModel;
import javax.swing.text.DefaultStyledDocument;
import javax.swing.text.PlainDocument;
import javax.swing.text.SimpleAttributeSet;
import javax.swing.text.StyleConstants;
import javax.swing.tree.DefaultMutableTreeNode;
import javax.swing.tree.DefaultTreeModel;
import javax.swing.undo.UndoManager;

public class Test {
    public static void main(String[] args) throws Exception {
        DefaultTableModel tm = new DefaultTableModel(new Object[] { "Name", "Score" }, 0);
        tm.addRow(new Object[] { "Alice", Integer.valueOf(95) });
        tm.addRow(new Object[] { "Bob", Integer.valueOf(88) });
        tm.setValueAt(Integer.valueOf(99), 0, 1);
        System.out.println("TABLE:" + tm.getRowCount() + "x" + tm.getColumnCount() + "|" + tm.getValueAt(0, 1));

        DefaultMutableTreeNode root = new DefaultMutableTreeNode("root");
        DefaultMutableTreeNode child = new DefaultMutableTreeNode("child");
        DefaultTreeModel tree = new DefaultTreeModel(root);
        tree.insertNodeInto(child, root, 0);
        System.out.println("TREE:" + tree.getChildCount(root) + "|" + tree.getChild(root, 0));

        PlainDocument doc = new PlainDocument();
        UndoManager undo = new UndoManager();
        doc.addUndoableEditListener(undo);
        doc.insertString(0, "hello", null);
        doc.insertString(5, " world", null);
        String beforeUndo = doc.getText(0, doc.getLength());
        undo.undo();
        String afterUndo = doc.getText(0, doc.getLength());
        undo.redo();
        String afterRedo = doc.getText(0, doc.getLength());
        System.out.println("DOC:" + beforeUndo + "|" + afterUndo + "|" + afterRedo);

        DefaultStyledDocument sdoc = new DefaultStyledDocument();
        SimpleAttributeSet bold = new SimpleAttributeSet();
        StyleConstants.setBold(bold, true);
        sdoc.insertString(0, "bold", bold);
        System.out.println("STYLED_BOLD:" + StyleConstants.isBold(sdoc.getCharacterElement(1).getAttributes()));

        InputMap im = new InputMap();
        ActionMap am = new ActionMap();
        KeyStroke ks = KeyStroke.getKeyStroke("ENTER");
        im.put(ks, "submit");
        am.put("submit", new AbstractAction("submit") {
            @Override
            public void actionPerformed(ActionEvent e) {}
        });
        System.out.println("KEYMAP:" + am.get(im.get(ks)).getValue(javax.swing.Action.NAME));
    }
}
