import java.io.ByteArrayOutputStream
import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

/** What Rust calls a processor, and what Android calls it. */
val allProcessors = mapOf("aarch64" to "arm64-v8a", "x86_64" to "x86_64")
/** `-Pwhiter.processors=x86_64` is enough for an emulator, and faster. */
val chosenProcessors = providers.gradleProperty("whiter.processors").map { chosen ->
    allProcessors.filterKeys { it in chosen.split(',') }
}.getOrElse(allProcessors)
val rust = rootDir.resolve("../..").canonicalFile
val minimum = 26
/** Everything of WhiteR VE has the same version. */
val version = providers.fileContents(layout.settingsDirectory.file("../../Cargo.toml")).asText.map { text ->
    Regex("""^version = "(\d+)\.(\d+)\.(\d+)"""", RegexOption.MULTILINE).find(text)?.groupValues
        ?: throw GradleException("Cargo.toml has no version")
}.get()

android {
    namespace = "com.whiterve.android"
    compileSdk = 37
    buildToolsVersion = "36.0.0"
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "com.whiterve.android"
        minSdk = minimum
        targetSdk = 36
        versionCode = version.drop(1).fold(0) { code, part -> code * 1000 + part.toInt() }
        versionName = version.drop(1).joinToString(".")
        ndk { abiFilters += chosenProcessors.values }
    }

    // Without these, a release is built as well, but nobody can install it.
    val keystore = providers.environmentVariable("WHITER_ANDROID_KEYSTORE").orNull
    if (keystore != null) {
        signingConfigs.create("release") {
            storeFile = file(keystore)
            storePassword = providers.environmentVariable("WHITER_ANDROID_KEYSTORE_PASSWORD").orNull
            keyAlias = providers.environmentVariable("WHITER_ANDROID_KEY").getOrElse("whiter")
            keyPassword = providers.environmentVariable("WHITER_ANDROID_KEY_PASSWORD").orNull ?: storePassword
        }
    }

    buildTypes {
        debug { applicationIdSuffix = ".debug" }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release")
        }
    }

    buildFeatures {
        buildConfig = true
        compose = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    bundle { language { enableSplit = false } }

    lint {
        warningsAsErrors = true
        // Newer versions of libraries are not a mistake in the code.
        disable += setOf("GradleDependency", "AndroidGradlePluginVersion", "NewerVersionAvailable", "OldTargetApi")
        // Which processors are built is a property that lint does not see.
        disable += "ChromeOsAbiSupport"
    }

    testOptions { unitTests.isReturnDefaultValues = true }
}

kotlin {
    compilerOptions { allWarningsAsErrors = true }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.09.00"))
    implementation("androidx.activity:activity-compose:1.13.1")
    implementation("androidx.appcompat:appcompat:1.8.0")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.core:core-ktx:1.20.0")
    implementation("androidx.glance:glance-appwidget:1.2.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.11.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.11.1")
    implementation("androidx.work:work-runtime:2.12.0")
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    debugImplementation("androidx.compose.ui:ui-tooling")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20261213")
}

/** Builds the bridge for every processor. Cargo itself knows what has changed. */
abstract class BuildBridge : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations
    @get:Internal abstract val workspace: DirectoryProperty
    @get:Internal abstract val ndk: DirectoryProperty
    @get:Input abstract val processors: MapProperty<String, String>
    @get:Input abstract val oldestAndroid: Property<Int>
    @get:OutputDirectory abstract val libraries: DirectoryProperty

    @TaskAction
    fun build() {
        val host = when {
            System.getProperty("os.name").startsWith("Windows") -> "windows-x86_64"
            System.getProperty("os.name").startsWith("Mac") -> "darwin-x86_64"
            else -> "linux-x86_64"
        }
        val tools = ndk.get().asFile.resolve("toolchains/llvm/prebuilt/$host/bin")
        val suffix = if (host.startsWith("windows")) ".exe" else ""
        val clang = tools.resolve("clang$suffix").path
        val known = processors.get().values
        val sysroot = ByteArrayOutputStream()
        exec.exec {
            workingDir = workspace.get().asFile
            commandLine("rustc", "--print", "sysroot")
            standardOutput = sysroot
        }
        val cargo = System.getenv("CARGO_HOME") ?: File(System.getProperty("user.home"), ".cargo").path
        // The directories of whoever builds it are nobody's business.
        val names = mapOf(cargo to "cargo", sysroot.toString().trim() to "rust", workspace.get().asFile.path to "whiter")
        val hidden = names.map { (path, name) -> "--remap-path-prefix=$path=$name" }
        libraries.get().asFile.listFiles().orEmpty().filter { it.name !in known }.forEach { it.deleteRecursively() }
        processors.get().forEach { (processor, abi) ->
            val target = "$processor-linux-android"
            val name = target.replace('-', '_')
            val api = "--target=$target${oldestAndroid.get()}"
            exec.exec {
                workingDir = workspace.get().asFile
                environment("CC_$name", clang)
                environment("CFLAGS_$name", api)
                environment("AR_$name", tools.resolve("llvm-ar$suffix").path)
                environment("CARGO_TARGET_${name.uppercase()}_LINKER", clang)
                environment("CARGO_ENCODED_RUSTFLAGS", (hidden + "-Clink-arg=$api").joinToString("\u001f"))
                commandLine("cargo", "build", "--locked", "--package", "whiter-ffi", "--lib", "--profile", "mobile", "--target", target)
            }
            val built = workspace.get().asFile.resolve("target/$target/mobile/libwhiter_ffi.so")
            val to = libraries.get().asFile.resolve("$abi/libwhiter_ffi.so")
            // The packaging only has to run again if something is different.
            if (!to.exists() || to.lastModified() < built.lastModified()) built.copyTo(to, overwrite = true)
        }
    }
}

/** Writes the Kotlin side of the bridge. */
abstract class WriteBindings : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations
    @get:Internal abstract val workspace: DirectoryProperty
    @get:InputDirectory @get:PathSensitive(PathSensitivity.RELATIVE) abstract val libraries: DirectoryProperty
    @get:InputFile @get:PathSensitive(PathSensitivity.NONE) abstract val config: RegularFileProperty
    @get:OutputDirectory abstract val sources: DirectoryProperty

    @TaskAction
    fun write() {
        sources.get().asFile.deleteRecursively()
        val library = libraries.get().asFile.walk().first { it.name == "libwhiter_ffi.so" }
        exec.exec {
            workingDir = workspace.get().asFile
            commandLine(
                "cargo", "run", "--quiet", "--package", "whiter-ffi", "--features", "bindgen", "--bin", "uniffi-bindgen", "--",
                "generate", "--language", "kotlin", "--no-format", "--out-dir", sources.get().asFile.path, library.path,
            )
        }
    }
}

/** Fonts and logos are the same as in the desktop client. */
abstract class ShareAssets : DefaultTask() {
    @get:InputDirectory @get:PathSensitive(PathSensitivity.RELATIVE) abstract val fonts: DirectoryProperty
    @get:InputDirectory @get:PathSensitive(PathSensitivity.RELATIVE) abstract val brand: DirectoryProperty
    @get:InputFile @get:PathSensitive(PathSensitivity.NONE) abstract val iconLicense: RegularFileProperty
    @get:OutputDirectory abstract val resources: DirectoryProperty

    @TaskAction
    fun share() {
        val to = resources.get().asFile
        fonts.get().asFile.listFiles().orEmpty().filter { it.extension == "ttf" }.forEach { font ->
            font.copyTo(to.resolve("font/${font.name.lowercase().replace('-', '_')}"), overwrite = true)
        }
        listOf("emblem", "wordmark").forEach { name ->
            brand.file("$name.webp").get().asFile.copyTo(to.resolve("raw/$name.webp"), overwrite = true)
        }
        val licenses = fonts.get().asFile.listFiles().orEmpty().filter { it.extension == "txt" } + iconLicense.get().asFile
        val texts = listOf("WhiteR VE is licensed under the Apache License 2.0.") + licenses.map { it.readText().trim() }
        to.resolve("raw/licenses.txt").writeText(texts.joinToString("\n\n----\n\n"))
    }
}

val buildBridge = tasks.register<BuildBridge>("buildBridge") {
    workspace = rust
    ndk = androidComponents.sdkComponents.ndkDirectory
    processors = chosenProcessors
    oldestAndroid = minimum
    // Only cargo knows whether something has to be done.
    outputs.upToDateWhen { false }
}
val writeBindings = tasks.register<WriteBindings>("writeBindings") {
    workspace = rust
    libraries = buildBridge.flatMap { it.libraries }
    config = rust.resolve("crates/whiter-ffi/uniffi.toml")
}
val shareAssets = tasks.register<ShareAssets>("shareAssets") {
    fonts = rust.resolve("apps/desktop/assets/fonts")
    brand = rust.resolve("apps/desktop/assets/brand")
    iconLicense = rust.resolve("apps/desktop/assets/icons/LICENSE")
}

androidComponents {
    onVariants { variant ->
        variant.sources.jniLibs?.addGeneratedSourceDirectory(buildBridge, BuildBridge::libraries)
        variant.sources.kotlin?.addGeneratedSourceDirectory(writeBindings, WriteBindings::sources)
        variant.sources.res?.addGeneratedSourceDirectory(shareAssets, ShareAssets::resources)
    }
}
