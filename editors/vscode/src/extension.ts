import * as fs from "node:fs";
import * as path from "node:path";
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

function resolveServerPath(context: vscode.ExtensionContext): string {
  const config = vscode.workspace.getConfiguration("sqlmod");
  const configured = config.get<string>("serverPath", "sqlmod");
  if (configured && configured !== "sqlmod") {
    return configured;
  }

  // Prefer the bundled platform binary when installed from a packaged VSIX
  const binName = process.platform === "win32" ? "sqlmod.exe" : "sqlmod";
  const bundled = path.join(context.extensionPath, "bin", binName);
  if (fs.existsSync(bundled)) {
    return bundled;
  }

  return configured || "sqlmod";
}

export async function activate(
  context: vscode.ExtensionContext,
): Promise<void> {
  const serverPath = resolveServerPath(context);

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
