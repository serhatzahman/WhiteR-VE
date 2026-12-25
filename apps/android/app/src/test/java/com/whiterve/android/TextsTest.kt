package com.whiterve.android

import java.io.File
import javax.xml.parsers.DocumentBuilderFactory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.NamedNodeMap

class TextsTest {
    private fun texts(folder: String, isWanted: (NamedNodeMap) -> Boolean = { true }): Map<String, String> {
        val file = File("src/main/res/$folder/strings.xml")
        val nodes = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file).getElementsByTagName("string")
        return (0 until nodes.length).map(nodes::item).filter { isWanted(it.attributes) }.associate { node ->
            node.attributes.getNamedItem("name").nodeValue to node.textContent
        }
    }

    @Test
    fun `both languages have the same texts with the same gaps`() {
        val gap = Regex("""%(\d+\$)?[ds]""")
        // Names are the same everywhere.
        val english = texts("values") { it.getNamedItem("translatable")?.nodeValue != "false" }
        val turkish = texts("values-tr")
        assertEquals(english.keys, turkish.keys)
        english.forEach { (name, text) ->
            assertEquals(name, gap.findAll(text).map { it.value }.toSet(), gap.findAll(turkish.getValue(name)).map { it.value }.toSet())
        }
    }

    @Test
    fun `no text has an emoji`() {
        (texts("values") + texts("values-tr").mapKeys { "tr ${it.key}" }).forEach { (name, text) ->
            assertTrue(name, text.codePoints().noneMatch { it >= 0x1F000 || it in 0x2600..0x27BF })
        }
    }
}
