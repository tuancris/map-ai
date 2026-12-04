package ai.mapai.mobile.ui

import ai.mapai.mobile.data.Question
import ai.mapai.mobile.data.Incoming
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties

fun questionHeading(question: Question) =
    if (question.kind == "ssh") "Agent muốn chạy lệnh trên máy chủ" else "Agent muốn chạy SQL"

/**
 * "Allow this command?" for the oldest waiting question. It cannot be
 * dismissed by tapping outside: the user must choose, like on the desktop.
 */
@Composable
fun QuestionDialog(question: Question, waiting: Int, onAnswer: (String) -> Unit) {
    ConfirmCommand(
        title = questionHeading(question),
        kind = question.kind,
        target = question.target,
        command = question.command,
        chatTitle = question.chatTitle,
        readOnly = question.readOnly,
        waiting = waiting,
        onAllowReads = if (question.kind == "db") ({ onAnswer("allow_reads") }) else null,
        onAllow = { onAnswer("allow") },
        onDeny = { onAnswer("deny") },
    )
}

@Composable
fun QuestionDialog(question: Incoming.JobQuestion, onAnswer: (Boolean) -> Unit) {
    ConfirmCommand(
        title = if (question.kind == "ssh") "Xác nhận lệnh SSH" else "Xác nhận lệnh SQL",
        kind = question.kind,
        target = question.target,
        command = question.command,
        onAllow = { onAnswer(true) },
        onDeny = { onAnswer(false) },
    )
}

@Composable
private fun ConfirmCommand(
    title: String,
    kind: String,
    target: String,
    command: String,
    chatTitle: String = "",
    readOnly: Boolean? = null,
    waiting: Int = 1,
    onAllowReads: (() -> Unit)? = null,
    onAllow: () -> Unit,
    onDeny: () -> Unit,
) {
    val p = MapAi.colors
    AlertDialog(
        onDismissRequest = {},
        properties = DialogProperties(dismissOnBackPress = false, dismissOnClickOutside = false),
        title = { Text(title, style = MaterialTheme.typography.titleMedium) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                if (chatTitle.isNotBlank()) {
                    Text("Từ chat: ${chatTitle}", style = MaterialTheme.typography.bodySmall, color = p.muted)
                }
                Text(
                    (if (kind == "ssh") "Máy chủ: " else "CSDL: ") + target,
                    style = MaterialTheme.typography.bodyMedium,
                    color = p.ink,
                )
                if (kind == "db" && readOnly != null) {
                    if (readOnly) {
                        Text("Câu lệnh chỉ đọc (SELECT)", style = MaterialTheme.typography.bodySmall, color = p.success)
                    } else {
                        Text(
                            "Câu lệnh có thể thay đổi dữ liệu",
                            style = MaterialTheme.typography.bodySmall,
                            color = p.warning,
                        )
                    }
                }
                SelectionContainer {
                    Text(
                        command,
                        style = Mono,
                        color = p.ink,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 260.dp)
                            .background(p.codeBg, RoundedCornerShape(8.dp))
                            .verticalScroll(rememberScrollState())
                            .horizontalScroll(rememberScrollState())
                            .padding(10.dp),
                    )
                }
                if (waiting > 1) {
                    Text("Còn ${waiting - 1} lệnh khác đang chờ.", style = MaterialTheme.typography.bodySmall, color = p.faint)
                }
                if (onAllowReads != null) {
                    TextButton(onClick = onAllowReads, modifier = Modifier.fillMaxWidth()) {
                        Text("Cho phép + tự chạy lệnh chỉ đọc trong chat này")
                    }
                }
            }
        },
        confirmButton = { Button(onClick = onAllow) { Text("Cho phép") } },
        dismissButton = { OutlinedButton(onClick = onDeny) { Text("Từ chối") } },
    )
}
