import java.time.Duration
import javax.inject.Inject
import org.gradle.api.tasks.testing.logging.TestExceptionFormat
import org.gradle.process.ExecOperations
import org.gradle.testing.jacoco.plugins.JacocoTaskExtension
import org.gradle.testing.jacoco.tasks.JacocoReport
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    jacoco
    alias(libs.plugins.kotlin.jvm)
    alias(libs.plugins.kotlin.serialization)
}

java {
    sourceCompatibility = JavaVersion.VERSION_11
    targetCompatibility = JavaVersion.VERSION_11
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_11)
        allWarningsAsErrors.set(true)
    }
}

/**
 * cargo for the tasks here, as app/build.gradle.kts has it. Android Studio on macOS starts Gradle
 * without the shell's PATH, so without the folder rustup installs cargo in: `path` is PATH with
 * that folder after the rest, and `executable` is cargo by its full path, since the JVM looks a
 * command up on its own PATH, not on the one it gives the process.
 */
object Cargo {
    // Read for each build: a Gradle daemon outlives the environment it started in.
    val path: String
        get() =
            listOfNotNull(System.getenv("PATH"), File(System.getenv("CARGO_HOME") ?: "${System.getProperty("user.home")}/.cargo", "bin").path)
                .joinToString(File.pathSeparator)

    val executable: String
        get() = path.split(File.pathSeparator).map { File(it, "cargo") }.firstOrNull { it.isFile && it.canExecute() }?.path ?: "cargo"
}

/**
 * River Pilot's native library (the Rust crate river-pilot-mobile-ffi) built for this computer, with its
 * `jvm-host` feature, which binds `MobileCore`'s hook as the Android build does. The kit's tests
 * load it; the Kotlin binding is generated from it. Needs cargo.
 */
abstract class HostLibrary : DefaultTask() {
    /** The workspace's Rust sources and manifests, its lock file and its toolchain. */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val workspace: DirectoryProperty

    /** Cargo's own build folder for it, kept apart from the workspace's. */
    @get:Internal
    abstract val cargoTarget: DirectoryProperty

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    @TaskAction
    fun build() {
        val target = cargoTarget.get().asFile
        exec.exec {
            workingDir = workspace.get().asFile
            environment("PATH", Cargo.path)
            environment("CARGO_TARGET_DIR", target.absolutePath)
            // For tests only: no debug info or incremental state, which made this folder many GB.
            environment("CARGO_PROFILE_DEV_DEBUG", "false")
            environment("CARGO_INCREMENTAL", "0")
            // The shared library alone: not the static one iOS links.
            commandLine(Cargo.executable, "rustc", "--locked", "-p", "river-pilot-mobile-ffi", "--lib", "--crate-type", "cdylib", "--features", "jvm-host")
        }
        val out = output.get().asFile
        out.deleteRecursively()
        out.mkdirs()
        val built = listOf("libriver_pilot_mobile_ffi.so", "libriver_pilot_mobile_ffi.dylib").map { target.resolve("debug/$it") }.first { it.isFile }
        built.copyTo(out.resolve(built.name))
    }
}

/** The Kotlin binding UniFFI generates from the native library (package uniffi.river_pilot_mobile_ffi). */
abstract class KotlinBinding : DefaultTask() {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val library: DirectoryProperty

    /** The bindgen crate's sources and workspace manifests. */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:Internal
    abstract val cargoTarget: DirectoryProperty

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    @TaskAction
    fun generate() {
        val out = output.get().asFile
        out.deleteRecursively()
        val built = library.get().asFile.listFiles().orEmpty().single()
        exec.exec {
            workingDir = workspace.get().asFile
            environment("PATH", Cargo.path)
            environment("CARGO_TARGET_DIR", cargoTarget.get().asFile.absolutePath)
            environment("CARGO_PROFILE_DEV_DEBUG", "false")
            environment("CARGO_INCREMENTAL", "0")
            commandLine(
                Cargo.executable, "run", "--locked", "--quiet", "-p", "river-pilot-sync-bindgen", "--",
                "generate", "--library", built.absolutePath, "--language", "kotlin", "--no-format", "--out-dir", out.absolutePath,
            )
        }
    }
}

val rustWorkspace = rootProject.layout.projectDirectory.dir("../..")
val rustTarget = layout.buildDirectory.dir("rust-host")
val mobileFfiCrates = listOf("mobile-ffi", "net", "phone-client", "relay-protocol", "sync")

val hostLibrary = tasks.register<HostLibrary>("hostLibrary") {
    sources.from(
        rustWorkspace.files("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"),
        mobileFfiCrates.map { crate ->
            rustWorkspace.dir("crates/$crate").asFileTree.matching {
                include("**/*.rs", "**/Cargo.toml", "**/uniffi.toml")
                exclude("**/tests/**")
            }
        },
    )
    workspace.set(rustWorkspace)
    cargoTarget.set(rustTarget)
    output.set(layout.buildDirectory.dir("generated/host-library"))
}

val kotlinBinding = tasks.register<KotlinBinding>("kotlinBinding") {
    library.set(hostLibrary.flatMap { it.output })
    sources.from(
        rustWorkspace.files("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"),
        rustWorkspace.dir("crates/sync-bindgen").asFileTree.matching {
            include("**/*.rs", "**/Cargo.toml")
            exclude("**/tests/**")
        },
    )
    workspace.set(rustWorkspace)
    cargoTarget.set(rustTarget)
    output.set(layout.buildDirectory.dir("generated/uniffi"))
}

// `-PriverPilot.kotlinBindingDir=<dir>` compiles against a binding generated already, building no Rust:
// CI's APK job takes the one its test job generated. The kit's tests still need the host library.
val prebuiltBinding: String? = providers.gradleProperty("riverPilot.kotlinBindingDir").orNull

kotlin.sourceSets.named("main") {
    if (prebuiltBinding != null) kotlin.srcDir(prebuiltBinding) else kotlin.srcDir(kotlinBinding.flatMap { it.output })
}

dependencies {
    // The binding's runtime: the app ships JNA's Android libraries (its AAR); tests use the jar.
    compileOnly(libs.jna)
    testImplementation(libs.jna)
    api(libs.kotlinx.coroutines.core)
    api(libs.kotlinx.serialization.json)
    implementation(libs.okhttp)
    implementation(libs.commonmark)
    implementation(libs.commonmark.autolink)
    implementation(libs.commonmark.tables)
    implementation(libs.commonmark.strikethrough)
    implementation(libs.commonmark.tasks)

    testImplementation(libs.junit)
    testImplementation(libs.kotlin.test)
    testImplementation(libs.kotlinx.coroutines.test)
    testImplementation(libs.okhttp.mockwebserver)
    testImplementation(libs.okhttp.tls)
}

val coverageEnabled = providers.gradleProperty("coverage").isPresent
val isCi = providers.environmentVariable("CI").isPresent

tasks.test {
    maxParallelForks = (Runtime.getRuntime().availableProcessors() / 2).coerceIn(1, 4)
    timeout.set(Duration.ofMinutes(10))
    extensions.configure<JacocoTaskExtension> {
        isEnabled = coverageEnabled
    }
    testLogging {
        if (isCi) {
            events("started", "failed", "skipped")
        } else {
            events("failed", "skipped")
        }
        exceptionFormat = TestExceptionFormat.FULL
        showStackTraces = true
    }
    // The JSON the Rust side writes for the iOS app, which both phone clients decode, and the
    // replies of `turns`, `items` and `body` it writes for its sync client. Named relative to the
    // project and declared as inputs, so a cached result follows the fixtures, not the checkout's
    // path.
    val usageFixture = rootDir.resolve("../ios/RiverPilotKit/Tests/RiverPilotKitTests/Resources/usage-allowlist.json").normalize()
    inputs.file(usageFixture).withPathSensitivity(PathSensitivity.RELATIVE)
    systemProperty("riverPilot.usageFixture", usageFixture.relativeTo(projectDir).path)
    val sharedFixtures = mapOf(
        "riverPilot.fixtures" to "../ios/Fixtures",
        "riverPilot.syncFixtures" to "../../crates/sync/fixtures",
    )
    for ((property, path) in sharedFixtures) {
        val directory = rootDir.resolve(path).normalize()
        inputs.dir(directory)
            .withPropertyName(property.replace('.', '_'))
            .withPathSensitivity(PathSensitivity.RELATIVE)
        // Relative to the test JVM's working directory, the module's folder: a test task that
        // sets another `workingDir` must pass absolute paths instead.
        systemProperty(property, directory.relativeTo(projectDir).path)
    }
    // Set by `scripts/android-test.sh direct`: this checkout's river-pilot-daemon and one from the latest
    // release before Iroh; empty skips IrohE2ETest.
    for (property in listOf("riverPilot.e2e.daemon", "riverPilot.e2e.olderDaemon")) {
        systemProperty(property, providers.gradleProperty(property).orNull.orEmpty())
    }
    // The native library built for this computer, which the binding (JNA) and `MobileCore`
    // (System.loadLibrary) load from there.
    val hostLibraryDir = hostLibrary.flatMap { it.output }
    inputs.dir(hostLibraryDir).withPropertyName("hostLibrary").withPathSensitivity(PathSensitivity.NONE)
    jvmArgumentProviders.add(
        CommandLineArgumentProvider {
            val dir = hostLibraryDir.get().asFile.absolutePath
            listOf("-DriverPilot.hostLibraryDir=$dir", "-Djna.library.path=$dir", "-Djava.library.path=$dir")
        }
    )
}

tasks.named<JacocoReport>("jacocoTestReport") {
    dependsOn(tasks.test)
    classDirectories.setFrom(
        files(
            classDirectories.files.map { dir ->
                fileTree(dir) { exclude("uniffi/**") }
            }
        )
    )
    reports {
        xml.required.set(true)
        html.required.set(true)
    }
}

tasks.named<org.jetbrains.kotlin.gradle.tasks.KotlinCompile>("compileTestKotlin") {
    compilerOptions.optIn.addAll(
        "kotlinx.coroutines.ExperimentalCoroutinesApi",
        "kotlinx.coroutines.DelicateCoroutinesApi",
    )
}
