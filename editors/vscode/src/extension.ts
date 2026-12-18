import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import {
  LanguageClient,
  LanguageClientOptions,
  ServerOptions,
} from "vscode-languageclient/node";
import { registerSqlmTomlProviders } from "./tomlSupport";

let client: LanguageClient | undefined;

interface CompiledSqlResponse {
  sql: string;
  errors: string[];
}

function resolveServerPath(context: vscode.ExtensionContext): string {
  const config = vscode.workspace.getConfiguration("sqlm");
  const configured = config.get<string>("serverPath", "sqlm");
  if (configured && configured !== "sqlm") {
    return configured;
  }

  // Prefer the bundled platform binary when installed from a packaged VSIX
  const binName = process.platform === "win32" ? "sqlm.exe" : "sqlm";
  const bundled = path.join(context.extensionPath, "bin", binName);
  if (fs.existsSync(bundled)) {
    return bundled;
  }

  return configured || "sqlm";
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
    documentSelector: [
      { scheme: "file", language: "sqlm" },
      { scheme: "file", language: "sqlm-toml" },
      { scheme: "file", pattern: "**/sqlm.toml" },
    ],
  };

  registerSqlmTomlProviders(context);

  const showCompiledCmd = vscode.commands.registerCommand(
    "sqlm.showCompiledSql",
    async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor || editor.document.languageId !== "sqlm") {
        vscode.window.showInformationMessage(
          "Open a .sqlm file to view compiled SQL.",
        );
        return;
      }
      if (!client || !client.isRunning()) {
        vscode.window.showWarningMessage(
          "sqlm language server is not running. Install the sqlm CLI or set sqlm.serverPath in settings.",
        );
        return;
      }

      const resp = await client.sendRequest<CompiledSqlResponse>(
        "sqlm/compiledSql",
        { uri: editor.document.uri.toString() },
      );

      if (resp.errors.length > 0) {
        vscode.window.showErrorMessage(`sqlm compile error: ${resp.errors[0]}`);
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

  client = new LanguageClient(
    "sqlm",
    "sqlm Language Server",
    serverOptions,
    clientOptions,
  );

  try {
    await client.start();
  } catch (err) {
    client = undefined;
    const message = err instanceof Error ? err.message : String(err);
    vscode.window.showWarningMessage(
      `sqlm language server could not start (${serverPath}): ${message}. Syntax highlighting remains active; install sqlm or configure "sqlm.serverPath" to enable diagnostics and hover.`,
    );
  }
}

export async function deactivate(): Promise<void> {
  if (client) {
    await client.stop();
  }
}
