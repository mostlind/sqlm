import * as vscode from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
} from "vscode-languageclient/node";

let client: LanguageClient | undefined;

interface CompiledSqlResponse {
  sql: string;
  errors: string[];
}

export async function activate(
  context: vscode.ExtensionContext,
): Promise<void> {
  const config = vscode.workspace.getConfiguration("sqlmod");
  const serverPath = config.get<string>("serverPath", "sqlmod");

  const serverOptions: ServerOptions = {
    command: serverPath,
    args: ["lsp"],
  };

  const clientOptions: LanguageClientOptions = {
    documentSelector: [{ scheme: "file", language: "sqlm" }],
  };

  client = new LanguageClient(
    "sqlmod",
    "sqlmod Language Server",
    serverOptions,
    clientOptions,
  );

  await client.start();

  const showCompiledCmd = vscode.commands.registerCommand(
    "sqlmod.showCompiledSql",
    async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor || editor.document.languageId !== "sqlm") {
        vscode.window.showInformationMessage(
          "Open a .sqlm file to view compiled SQL.",
        );
        return;
      }
      if (!client) {
        return;
      }

      const resp = await client.sendRequest<CompiledSqlResponse>(
        "sqlmod/compiledSql",
        { uri: editor.document.uri.toString() },
      );

      if (resp.errors.length > 0) {
        vscode.window.showErrorMessage(
          `sqlmod compile error: ${resp.errors[0]}`,
        );
        return;
      }

      const doc = await vscode.workspace.openTextDocument({
        content: resp.sql,
        language: "sql",
      });
      await vscode.window.showTextDocument(doc, {
        viewColumn: vscode.ViewColumn.Beside,
        preserveFocus: true,
      });
    },
  );

  context.subscriptions.push(showCompiledCmd);
}

export async function deactivate(): Promise<void> {
  if (client) {
    await client.stop();
  }
}
