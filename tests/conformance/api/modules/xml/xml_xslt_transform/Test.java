import java.io.*;
import java.nio.charset.StandardCharsets;
import javax.xml.parsers.*;
import javax.xml.transform.*;
import javax.xml.transform.dom.DOMSource;
import javax.xml.transform.stream.*;
import org.w3c.dom.Document;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        String xml = "<msg><name>Ristretto</name><ver>25</ver></msg>";
        String xsl = "<xsl:stylesheet version='1.0' xmlns:xsl='http://www.w3.org/1999/XSL/Transform'>"
                   + "<xsl:output method='text'/>"
                   + "<xsl:template match='/msg'><xsl:value-of select='name'/>-<xsl:value-of select='ver'/></xsl:template>"
                   + "</xsl:stylesheet>";

        // Identity DOM -> String serialization
        Document doc = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(new ByteArrayInputStream(xml.getBytes(StandardCharsets.UTF_8)));
        TransformerFactory tf = TransformerFactory.newInstance();
        Transformer identity = tf.newTransformer();
        identity.setOutputProperty(OutputKeys.OMIT_XML_DECLARATION, "yes");
        StringWriter idOut = new StringWriter();
        identity.transform(new DOMSource(doc), new StreamResult(idOut));
        Checks.assertTrue(idOut.toString().contains("<name>Ristretto</name>"), "identity transform");

        // XSLT stylesheet transform
        Transformer xslt = tf.newTransformer(new StreamSource(new StringReader(xsl)));
        StringWriter xsltOut = new StringWriter();
        xslt.transform(new StreamSource(new StringReader(xml)), new StreamResult(xsltOut));
        Checks.assertEquals(xsltOut.toString().trim(), "Ristretto-25", "XSLT output");

        System.out.println("API.MODULES.XML_XSLT_TRANSFORM passed");
    }
}
