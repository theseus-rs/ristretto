import java.io.*;
import java.nio.charset.StandardCharsets;
import javax.xml.parsers.*;
import javax.xml.xpath.*;
import org.w3c.dom.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        String xml = "<catalog><book id='b1'><title>JVMS</title><pages>600</pages></book>"
                   + "<book id='b2'><title>JLS</title><pages>800</pages></book></catalog>";

        DocumentBuilderFactory dbf = DocumentBuilderFactory.newInstance();
        DocumentBuilder db = dbf.newDocumentBuilder();
        Document doc = db.parse(new ByteArrayInputStream(xml.getBytes(StandardCharsets.UTF_8)));

        Element root = doc.getDocumentElement();
        Checks.assertEquals(root.getTagName(), "catalog", "root tag");
        NodeList books = root.getElementsByTagName("book");
        Checks.assertEquals(books.getLength(), 2, "two books");

        // DOM mutation: add a 3rd book
        Element book3 = doc.createElement("book");
        book3.setAttribute("id", "b3");
        Element title3 = doc.createElement("title");
        title3.setTextContent("TCK");
        book3.appendChild(title3);
        root.appendChild(book3);

        XPath xpath = XPathFactory.newInstance().newXPath();
        Checks.assertEquals(xpath.evaluate("count(/catalog/book)", doc), "3", "XPath count");
        Checks.assertEquals(xpath.evaluate("/catalog/book[@id='b2']/title/text()", doc), "JLS", "XPath predicate");
        Checks.assertEquals(xpath.evaluate("/catalog/book[@id='b3']/title/text()", doc), "TCK", "XPath mutated node");

        System.out.println("API.MODULES.XML_DOM_XPATH passed");
    }
}
