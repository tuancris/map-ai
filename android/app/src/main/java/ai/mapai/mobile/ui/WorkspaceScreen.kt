package ai.mapai.mobile.ui

import ai.mapai.mobile.data.Connection
import ai.mapai.mobile.data.Phase
import ai.mapai.mobile.data.QuerySet
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

enum class WorkspaceTab(val label: String) { Chat("Chat"), Database("CSDL"), Ssh("SSH") }

@Composable
fun WorkspaceNav(tab: WorkspaceTab, onSelect: (WorkspaceTab) -> Unit) {
    NavigationBar {
        for (item in WorkspaceTab.entries) {
            NavigationBarItem(
                selected = tab == item,
                onClick = { onSelect(item) },
                label = { Text(item.label) },
                icon = {
                    val icon = when (item) {
                        WorkspaceTab.Chat -> Icons.Filled.Email
                        WorkspaceTab.Database -> Icons.AutoMirrored.Filled.List
                        WorkspaceTab.Ssh -> Icons.Filled.Build
                    }
                    Icon(icon, contentDescription = null)
                },
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun WorkspaceScreen(
    tab: WorkspaceTab,
    connection: Connection,
    phase: Phase,
    computer: String?,
    snackbar: SnackbarHostState,
) {
    val version by connection.workspaceVersion.collectAsStateWithLifecycle()
    val databases by connection.databases.collectAsStateWithLifecycle()
    val hosts by connection.hosts.collectAsStateWithLifecycle()
    var selected by rememberSaveable { mutableStateOf<Long?>(null) }
    val ssh = tab == WorkspaceTab.Ssh
    val ready = phase == Phase.Online && version >= 2
    val host = hosts?.find { it.id == selected }
    val database = databases?.find { it.id == selected }
    fun refresh() {
        if (ssh) connection.loadSshHosts() else connection.loadDatabases()
    }
    LaunchedEffect(ready) { if (ready) refresh() }
    BackHandler(selected != null) { selected = null }

    Scaffold(
        snackbarHost = { SnackbarHost(snackbar) },
        containerColor = MapAi.colors.canvas,
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(host?.title ?: database?.title ?: if (ssh) "Máy chủ SSH" else "Cơ sở dữ liệu")
                        ConnectionLine(phase, computer)
                    }
                },
                navigationIcon = {
                    if (selected != null) {
                        IconButton(onClick = { selected = null }) {
                            Icon(Icons.AutoMirrored.Filled.ArrowBack, "Quay lại")
                        }
                    }
                },
                actions = {
                    if (selected == null && ready) TextButton(onClick = { refresh() }) { Text("Làm mới") }
                },
            )
        },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            when {
                phase == Phase.Online && version == 1 ->
                    Text("Hãy cập nhật Map AI trên máy tính để dùng tab này.", Modifier.padding(16.dp))
                host != null -> SshConsole(connection, host.id, ready)
                database != null -> DatabaseConsole(connection, database.id, database.database, database.readOnly, ready)
                ssh && hosts != null -> LazyColumn {
                    if (hosts.orEmpty().isEmpty()) item { EmptyWorkspace("Chưa có máy chủ SSH đã lưu.") }
                    items(hosts.orEmpty(), key = { it.id }) { item ->
                        ListItem(
                            headlineContent = { Text(item.title) },
                            supportingContent = { Text(listOf(item.target, item.group).filter(String::isNotEmpty).joinToString(" · ")) },
                            modifier = Modifier.clickable { selected = item.id },
                        )
                    }
                }
                !ssh && databases != null -> LazyColumn {
                    if (databases.orEmpty().isEmpty()) item { EmptyWorkspace("Chưa có kết nối CSDL đã lưu.") }
                    items(databases.orEmpty(), key = { it.id }) { item ->
                        ListItem(
                            headlineContent = { Text(item.title) },
                            supportingContent = { Text(item.subtitle) },
                            modifier = Modifier.clickable { selected = item.id },
                        )
                    }
                }
                ready || phase == Phase.Connecting || phase == Phase.Online ->
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                else -> EmptyWorkspace("Chưa kết nối được với máy tính.")
            }
        }
    }
}

@Composable
private fun EmptyWorkspace(message: String) {
    Text(message, Modifier.padding(16.dp), color = MapAi.colors.muted)
}

@Composable
private fun SshConsole(connection: Connection, host: Long, ready: Boolean) {
    val history by connection.history.collectAsStateWithLifecycle()
    val activeJob by connection.job.collectAsStateWithLifecycle()
    val result by connection.sshResult.collectAsStateWithLifecycle()
    var command by rememberSaveable(host) { mutableStateOf("") }
    var cwd by rememberSaveable(host) { mutableStateOf("") }
    var job by rememberSaveable(host) { mutableStateOf<Long?>(null) }
    val last = result?.takeIf { it.host == host && it.job == job }
    val matching = history?.takeIf { it.host == host }?.commands.orEmpty()
    val suggestions = remember(matching, command) { sshSuggestions(matching, command) }
    val canRun = ready && activeJob == null && command.isNotBlank()
    val focus = remember { FocusRequester() }

    fun run() {
        if (canRun) connection.runSsh(host, command, cwd)?.let { job = it }
    }
    LaunchedEffect(host, ready) { if (ready) connection.loadSshHistory(host) }
    LaunchedEffect(last) { last?.cwd?.let { cwd = it } }
    val chunks = remember(last) {
        last?.output.orEmpty().lineSequence().flatMap { it.chunked(1500).ifEmpty { listOf("") }.asSequence() }
            .chunked(16).map { it.joinToString("\n") }.toList()
    }
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item {
            if (cwd.isNotBlank()) Text(cwd, style = Mono, color = MapAi.colors.muted)
            OutlinedTextField(
                value = command,
                onValueChange = { command = it },
                label = { Text("Lệnh SSH") },
                singleLine = true,
                textStyle = Mono,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go, autoCorrectEnabled = false),
                keyboardActions = KeyboardActions(onGo = { run() }),
                modifier = Modifier.fillMaxWidth().focusRequester(focus).onPreviewKeyEvent {
                    if (it.key != Key.Enter) false else {
                        if (it.type == KeyEventType.KeyUp) run()
                        true
                    }
                },
            )
            for (suggestion in suggestions) {
                Text(
                    suggestion,
                    Modifier.fillMaxWidth().clickable {
                        command = suggestion
                        focus.requestFocus()
                    }.padding(horizontal = 12.dp, vertical = 10.dp),
                    style = Mono,
                )
            }
            RunControls(canRun, job?.takeIf { it == activeJob }, { run() }) { connection.cancelJob(it) }
        }
        last?.let { done ->
            item {
                done.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                done.stopped?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                done.status?.let { Text("Mã thoát $it", style = MaterialTheme.typography.labelLarge) }
                if (done.cut) Text("Đầu ra đã được rút gọn.")
            }
            items(chunks) { chunk -> SelectionContainer { Text(chunk, style = Mono) } }
        }
    }
}

internal fun sshSuggestions(history: List<String>, typed: String): List<String> {
    val input = typed.trimStart()
    if (input.isBlank()) return emptyList()
    return history.asSequence()
        .filter { it != input && it.contains(input, ignoreCase = true) }
        .distinct()
        .sortedBy { !it.startsWith(input, ignoreCase = true) }
        .take(6)
        .toList()
}

@Composable
private fun DatabaseConsole(connection: Connection, id: Long, defaultDb: String, readOnly: Boolean, ready: Boolean) {
    val activeJob by connection.job.collectAsStateWithLifecycle()
    val result by connection.dbResult.collectAsStateWithLifecycle()
    var database by rememberSaveable(id) { mutableStateOf(defaultDb) }
    var sql by rememberSaveable(id) { mutableStateOf("") }
    var job by rememberSaveable(id) { mutableStateOf<Long?>(null) }
    val last = result?.takeIf { it.job == job }

    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item {
            if (defaultDb.isNotEmpty()) {
                OutlinedTextField(
                    value = database,
                    onValueChange = { database = it },
                    label = { Text("Cơ sở dữ liệu") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            if (readOnly) Text("Kết nối chỉ đọc", color = MapAi.colors.muted)
            OutlinedTextField(
                value = sql,
                onValueChange = { sql = it },
                label = { Text("Câu lệnh SQL") },
                minLines = 4,
                maxLines = 8,
                textStyle = Mono,
                modifier = Modifier.fillMaxWidth(),
            )
            RunControls(
                ready && activeJob == null && sql.isNotBlank(),
                job?.takeIf { it == activeJob },
                { connection.runDb(id, database.trim(), sql)?.let { job = it } },
                { connection.cancelJob(it) },
            )
        }
        last?.error?.let { error -> item { Text(error, color = MaterialTheme.colorScheme.error) } }
        last?.result?.let { done ->
            item {
                Text("${done.elapsedMs} ms", style = MaterialTheme.typography.labelLarge)
                if (done.cut) Text("Kết quả đã được rút gọn.")
                for (notice in done.notices) Text(notice)
            }
            items(done.sets) { set -> QueryTable(set) }
        }
    }
}

@Composable
private fun RunControls(enabled: Boolean, job: Long?, onRun: () -> Unit, onCancel: (Long) -> Unit) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = onRun, enabled = enabled) { Text("Chạy") }
        if (job != null) TextButton(onClick = { onCancel(job) }) { Text("Dừng") }
    }
    if (job != null) LinearProgressIndicator(Modifier.fillMaxWidth())
}

@Composable
private fun QueryTable(set: QuerySet) {
    val colors = MapAi.colors
    val widths = remember(set.columns, set.rows) {
        set.columns.mapIndexed { index, name ->
            val largest = set.rows.take(30).maxOfOrNull { it.getOrNull(index)?.length ?: 4 } ?: 0
            ((maxOf(name.length, largest) + 2) * 8).coerceIn(84, 240).dp
        }
    }
    Column {
        if (set.command.isNotBlank()) Text(set.command, style = MaterialTheme.typography.labelLarge)
        if (set.columns.isEmpty()) {
            set.affected?.let { Text("$it dòng ảnh hưởng") }
            return@Column
        }
        Text("${set.rows.size} dòng" + if (set.more) " · còn thêm" else "")
        val scroll = rememberScrollState()
        val width = widths.fold(0.dp) { a, b -> a + b }
        Column(Modifier.horizontalScroll(scroll).width(width)) {
            Row(Modifier.background(colors.bubble)) {
                for ((index, name) in set.columns.withIndex()) {
                    Text(name, Modifier.width(widths[index]).padding(8.dp), style = MaterialTheme.typography.labelLarge)
                }
            }
            LazyColumn(Modifier.heightIn(max = 320.dp)) {
                itemsIndexed(set.rows) { rowIndex, row ->
                    val background = if (rowIndex % 2 == 0) colors.canvas else colors.codeBg
                    SelectionContainer {
                        Row(Modifier.background(background)) {
                            for (index in set.columns.indices) {
                                val numeric = set.numeric.getOrElse(index) { false }
                                Text(
                                    text = row.getOrNull(index) ?: "NULL",
                                    modifier = Modifier.width(widths[index]).padding(8.dp),
                                    style = Mono,
                                    textAlign = if (numeric) TextAlign.End else TextAlign.Start,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
