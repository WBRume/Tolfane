import { fileURLToPath } from "node:url"
import { readFileSync } from "node:fs"

const endpoint = process.env.WORKSPACE_JOINT_URL
const token = readFileSync(process.env.WORKSPACE_JOINT_CREDENTIAL, "utf8").trim()
const tools = new Set(["read", "edit", "write", "grep", "glob", "shell"])
const queues = new Map()

async function call(action, data) {
  const response = await fetch(endpoint + "/" + action, {
    method: "POST", headers: {Authorization: "Bearer " + token, "Content-Type": "application/json"},
    body: JSON.stringify(data), signal: AbortSignal.timeout(75000),
  })
  const result = await response.json()
  if (!response.ok) throw new Error(result.detail || "Workspace tool refused")
  return result
}

async function serialize(session, operation) {
  const previous = queues.get(session) ?? Promise.resolve()
  const current = previous.then(operation, operation)
  queues.set(session, current)
  try { return await current } finally {
    if (queues.get(session) === current) queues.delete(session)
  }
}

export default {
  id: "workspace-joint",
  async setup(ctx) {
    if (typeof ctx.location.directory !== "string") throw new Error("Missing workspace directory")
    if (!/\/joint-work\/[^/]+\/?$/.test(ctx.location.directory)) return
    await ctx.shell.hook("create.before", event => { event.shell = fileURLToPath(new URL("./bash",import.meta.url)) })
    await ctx.tool.hook("execute.before", event => {
      if (!tools.has(event.tool)) throw new Error("Tool unavailable in isolated workspace")
    })
    await ctx.tool.transform(editor => {
      for (const name of tools) {
        editor.update(name, tool => {
          const execute = tool.execute
          tool.execute = (input, context) => serialize(context.sessionID, async () => {
            const id = {sid: context.sessionID, mid: context.messageID, call: context.id, tool: name}
            const {replacement} = await call("begin", {...id, input})
            let result
            try { result = await execute(replacement ? {...input, ...replacement} : input, context) }
            catch (error) { await call("abort", id); throw error }
            const {feedback} = await call("end", id)
            // Read and Shell render content directly. Preserve structured
            // tool output and exit status for programmatic consumers.
            if (!feedback) return result
            if (Array.isArray(result.content)) return {...result, content: [...result.content, {type: "text", text: feedback}]}
            if (typeof result.content === "string") return {...result, content: result.content + "\n" + feedback}
            if (typeof result.output === "string") return {...result, output: result.output + "\n" + feedback}
            return result
          })
        })
      }
    })
  },
}
