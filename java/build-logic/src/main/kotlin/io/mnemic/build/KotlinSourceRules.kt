// SPDX-License-Identifier: Apache-2.0
package io.mnemic.build

import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.tasks.IgnoreEmptyDirectories
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.SkipWhenEmpty
import org.gradle.api.tasks.TaskAction

/**
 * Holds Kotlin sources to the repository's rules that ktfmt cannot decide, as Checkstyle does for Java: every file starts
 * with the SPDX line, and the body of an `if`, `else`, `for`, `while` or `do` statement is a block, never a statement on
 * its header's line. An `if` that starts its line is a statement; one inside an expression is Kotlin's conditional
 * expression, and `else ->` is a branch of `when`, both of which the rule leaves alone.
 */
abstract class KotlinSourceRules : DefaultTask() {
    @get:InputFiles
    @get:SkipWhenEmpty
    @get:IgnoreEmptyDirectories
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @TaskAction
    fun check() {
        val problems = mutableListOf<String>()
        for (file in sources.files.sorted()) {
            val lines = file.readLines()
            if (lines.firstOrNull() != SPDX) {
                problems += "$file:1: the first line is not '$SPDX'."
            }
            lines.forEachIndexed { index, line ->
                val problem = bodyOnHeaderLine(line)
                if (problem != null) {
                    problems += "$file:${index + 1}: $problem"
                }
            }
        }
        if (problems.isNotEmpty()) {
            throw GradleException(problems.joinToString("\n", "Kotlin sources break the repository's rules:\n"))
        }
    }

    private companion object {
        const val SPDX = "// SPDX-License-Identifier: Apache-2.0"
        val CONDITION = Regex("""^\s*(?:}\s*)?(?:else\s+)?(?:if|for|while)\s*\(""")
        val ELSE = Regex("""^\s*(?:}\s*)?else\b(?!\s+if\b)(?!\s*->)(.*)$""")
        val DO = Regex("""^\s*do\b(.*)$""")

        /** What is wrong with a line whose control-flow header carries its body, or `null`. */
        fun bodyOnHeaderLine(line: String): String? {
            val code = line.substringBefore("//")
            val condition = CONDITION.find(code)
            if (condition != null) {
                val rest = afterParentheses(code, condition.range.last) ?: return null
                if (rest.isNotEmpty() && !rest.startsWith("{")) {
                    return "the body of a control-flow statement goes in a block on the lines after its header."
                }
                return null
            }
            for (header in listOf(ELSE, DO)) {
                val match = header.find(code)
                if (match != null) {
                    val rest = match.groupValues[1].trim()
                    if (rest.isNotEmpty() && !rest.startsWith("{")) {
                        return "the body of a control-flow statement goes in a block on the lines after its header."
                    }
                }
            }
            return null
        }

        /** The text after the parentheses that open at `open`, trimmed, or `null` when they close on a later line. */
        fun afterParentheses(code: String, open: Int): String? {
            var depth = 0
            var index = open
            while (index < code.length) {
                when (code[index]) {
                    '(' -> depth++
                    ')' -> {
                        depth--
                        if (depth == 0) {
                            return code.substring(index + 1).trim()
                        }
                    }
                }
                index++
            }
            return null
        }
    }
}
