package com.whiterve.android

import com.whiterve.android.bridge.CreateOptions
import com.whiterve.android.bridge.Pool
import com.whiterve.android.bridge.QuestionKind
import com.whiterve.android.bridge.StoreApp
import com.whiterve.android.bridge.StoreQuestion
import com.whiterve.android.bridge.Wording
import com.whiterve.android.ui.Answers
import com.whiterve.android.ui.Category
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class AnswersTest {
    private fun question(name: String, kind: QuestionKind, proposal: String? = null, options: List<String> = emptyList()) =
        StoreQuestion(name, Wording(name, name), kind, proposal, options, null)

    private val app = StoreApp(
        id = "minecraft",
        name = "Minecraft",
        category = "games",
        about = Wording("Game", "Oyun"),
        website = "https://example.com",
        memory = 1u,
        diskGib = 20u,
        questions = listOf(
            question("PORT", QuestionKind.PORT, "25565"),
            question("MODE", QuestionKind.CHOICE, "creative", listOf("survival", "creative")),
            question("TZ", QuestionKind.TIMEZONE),
            question("EULA", QuestionKind.AGREEMENT),
            question("password", QuestionKind.PASSWORD),
        ),
        after = null,
    )

    private fun answers(vararg projects: String, app: StoreApp = this.app) = Answers(
        app,
        CreateOptions(
            freeVmid = 100u, projects = projects.toList(), hosts = listOf("a"),
            pools = listOf(Pool("local", "dir", true, 100u, 50u, trend = null)),
            bridges = emptyList(), sshKeys = emptyList(), passwords = emptyList(), tailscaleKeys = emptyList(),
            images = emptyList(), isos = emptyList(), templates = emptyList(),
        ),
        "Europe/Istanbul",
    )

    @Test
    fun `an application is installed when every question is answered`() {
        val answers = answers("home")
        assertNull(answers.finish())
        answers.values["EULA"] = "true"
        assertNull(answers.finish())
        answers.values["password"] = "a-long-password"
        val action = answers.finish()
        assertEquals("home", action?.project)
        assertEquals("local", action?.pool)
        assertEquals("Europe/Istanbul", action?.values?.get("TZ"))
        assertEquals("creative", action?.values?.get("MODE"))
        answers.values["PORT"] = "70000"
        assertNull(answers.finish())
    }

    @Test
    fun `a folder is optional and only sent if one is chosen`() {
        val answers = answers("home", app = app.copy(questions = listOf(question("MEDIA", QuestionKind.FOLDER))))
        assertEquals(emptyMap<String, String>(), answers.finish()?.values)
        answers.values["MEDIA"] = "films"
        assertEquals(mapOf("MEDIA" to "films"), answers.finish()?.values)
    }

    @Test
    fun `a project is chosen if there are several`() {
        val answers = answers("home", "work")
        answers.values["EULA"] = "true"
        answers.values["password"] = "a-long-password"
        assertNull(answers.finish())
        answers.project = "work"
        assertNotNull(answers.finish())
    }

    @Test
    fun `categories that nobody knows yet have a place`() {
        assertEquals(Category.MEDIA, Category.of("media"))
        assertEquals(Category.OTHER, Category.of("astronomy"))
    }
}
