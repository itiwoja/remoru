import groovy.json.JsonSlurper
import java.util.Properties

plugins {
    id("com.android.application")
}

// 文言は i18n/ja.json・i18n/en.json の android.* と app.name から作る（CLAUDE.md「画面の文言は辞書のキーで書く」）
abstract class GenerateStrings : DefaultTask() {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val i18nDir: DirectoryProperty

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun run() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        // en を既定（values）、ja を values-ja にする
        for ((lang, dir) in listOf("en" to "values", "ja" to "values-ja")) {
            @Suppress("UNCHECKED_CAST")
            val dict = JsonSlurper().parse(i18nDir.file("$lang.json").get().asFile, "UTF-8") as Map<String, Any?>
            val entries = dict.filterKeys { it == "app.name" || it.startsWith("android.") }.toSortedMap()
            val xml = buildString {
                append("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- i18n/$lang.json から生成。手で直さない -->\n<resources>\n")
                for ((key, value) in entries) {
                    append("    <string name=\"").append(key.replace('.', '_')).append("\">")
                    append(escape(value as String)).append("</string>\n")
                }
                append("</resources>\n")
            }
            File(out, dir).mkdirs()
            File(out, "$dir/strings.xml").writeText(xml, Charsets.UTF_8)
        }
    }

    // Android の文字列リソースで特別な意味を持つ文字を外す
    private fun escape(s: String): String {
        val sb = StringBuilder()
        s.forEachIndexed { i, c ->
            when {
                c == '&' -> sb.append("&amp;")
                c == '<' -> sb.append("&lt;")
                c == '>' -> sb.append("&gt;")
                c == '\'' -> sb.append("\\'")
                c == '"' -> sb.append("\\\"")
                c == '\\' -> sb.append("\\\\")
                c == '\n' -> sb.append("\\n")
                c == '%' -> sb.append("%%")
                i == 0 && (c == '@' || c == '?') -> sb.append('\\').append(c)
                else -> sb.append(c)
            }
        }
        return sb.toString()
    }
}

val generateStrings = tasks.register<GenerateStrings>("generateStrings") {
    i18nDir.set(rootProject.layout.projectDirectory.dir("../i18n"))
    outputDir.set(layout.buildDirectory.dir("generated/i18n/res"))
}

// 署名の鍵は android/keystore.properties（コミットしない）。無ければ release も debug の鍵で署名する
val keystoreProps = Properties().apply {
    val f = rootProject.file("keystore.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}

android {
    namespace = "io.github.itiwoja.remoru"
    compileSdk = 37

    defaultConfig {
        applicationId = "io.github.itiwoja.remoru"
        minSdk = 30
        targetSdk = 37
        versionCode = (findProperty("versionCode") as String?)?.toInt() ?: 1
        versionName = (findProperty("versionName") as String?) ?: "0.0.0-dev"
    }

    signingConfigs {
        if (keystoreProps.isNotEmpty()) {
            create("release") {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

androidComponents {
    onVariants { variant ->
        variant.sources.res?.addGeneratedSourceDirectory(generateStrings, GenerateStrings::outputDir)
    }
}

dependencies {
    testImplementation("junit:junit:4.13.2")
}
