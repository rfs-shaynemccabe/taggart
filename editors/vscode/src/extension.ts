import * as fs from "fs";
import * as path from "path";
import {
  commands,
  ExtensionContext,
  StatusBarAlignment,
  StatusBarItem,
  Uri,
  window,
  workspace,
} from "vscode";
import { LanguageClient, LanguageClientOptions, ServerOptions } from "vscode-languageclient/node";

const KERNEL_URI = "taggart:/kernel@1.tg";

interface Status {
  source: string;
  detail: string;
}

let client: LanguageClient | undefined;
let status: StatusBarItem | undefined;
let poll: NodeJS.Timeout | undefined;

/** The server binary: the setting, the bundled copy, the workspace's build, then the PATH. */
function serverPath(context: ExtensionContext): string {
  const exe = process.platform === "win32" ? "taggart-ls.exe" : "taggart-ls";
  const configured = workspace.getConfiguration("taggart").get<string>("server.path");
  if (configured) {
    const folder = workspace.workspaceFolders?.[0]?.uri.fsPath ?? "";
    return configured.replace("${workspaceFolder}", folder);
  }
  const bundled = context.asAbsolutePath(path.join("server", exe));
  if (fs.existsSync(bundled)) {
    return bundled;
  }
  for (const folder of workspace.workspaceFolders ?? []) {
    for (const profile of ["release", "debug"]) {
      const built = path.join(folder.uri.fsPath, "target", profile, exe);
      if (fs.existsSync(built)) {
        return built;
      }
    }
  }
  return exe;
}

async function start(context: ExtensionContext): Promise<void> {
  const command = serverPath(context);
  const serverOptions: ServerOptions = { run: { command }, debug: { command } };
  const clientOptions: LanguageClientOptions = {
    documentSelector: [
      { language: "taggart" },
      { language: "taggart-session" },
      { language: "taggart-suite" },
    ],
    synchronize: { fileEvents: workspace.createFileSystemWatcher("**/*.tg") },
    initializationOptions: { store: workspace.getConfiguration("taggart").get<string>("store") ?? "" },
    // The server names the kernel `taggart:/kernel@1.tg`; keep the `@` unescaped.
    uriConverters: {
      code2Protocol: (uri) => (uri.scheme === "taggart" ? uri.toString(true) : uri.toString()),
      protocol2Code: (value) => Uri.parse(value),
    },
  };
  client = new LanguageClient("taggart", "Taggart", serverOptions, clientOptions);
  try {
    await client.start();
  } catch (e) {
    window.showErrorMessage(
      `Taggart: could not start ${command}. Build it with \`cargo build -p taggart-ls\` or set taggart.server.path. (${e})`,
    );
    client = undefined;
    return;
  }
  await refreshStatus();
}

async function stop(): Promise<void> {
  const c = client;
  client = undefined;
  if (c) {
    await c.stop();
  }
}

async function refreshStatus(): Promise<void> {
  if (!status) {
    return;
  }
  if (!client) {
    status.text = "$(error) Taggart";
    status.tooltip = "The Taggart language server is not running";
    status.show();
    return;
  }
  try {
    const s = await client.sendRequest<Status>("taggart/status");
    status.text = s.source === "store" ? "$(database) Taggart: store" : "$(file-code) Taggart: workspace";
    status.tooltip = s.detail;
    status.show();
  } catch {
    status.hide();
  }
}

export async function activate(context: ExtensionContext): Promise<void> {
  status = window.createStatusBarItem(StatusBarAlignment.Right, 100);
  status.command = "taggart.restartServer";
  context.subscriptions.push(status);

  context.subscriptions.push(
    workspace.registerTextDocumentContentProvider("taggart", {
      provideTextDocumentContent: async (uri) => {
        if (!client) {
          return "";
        }
        const text = await client.sendRequest<string | null>("taggart/virtualDocument", { uri: uri.toString(true) });
        return text ?? "";
      },
    }),
    commands.registerCommand("taggart.restartServer", async () => {
      await stop();
      await start(context);
    }),
    commands.registerCommand("taggart.showKernel", async () => {
      const found = await workspace.findFiles("**/taggart-kernel/kernel@1.tg", "**/target/**", 1);
      const doc = await workspace.openTextDocument(found[0] ?? Uri.parse(KERNEL_URI));
      await window.showTextDocument(doc, { preview: true });
    }),
    workspace.onDidChangeConfiguration(async (e) => {
      if (e.affectsConfiguration("taggart.server.path") || e.affectsConfiguration("taggart.store")) {
        await stop();
        await start(context);
      }
    }),
  );

  await start(context);
  poll = setInterval(() => void refreshStatus(), 30_000);
}

export async function deactivate(): Promise<void> {
  if (poll) {
    clearInterval(poll);
  }
  await stop();
}
