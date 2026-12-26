import { fileURLToPath } from "node:url"
import { readFileSync } from "node:fs"

const socket = process.env.WORKSPACE_JOINT_SOCKET
if (!/^(127\.0\.0\.1|\[::1\]):\d{1,5}$/.test(socket)) throw new Error("Local workspace agent required")
const endpoint = new URL("/joint", "http://" + socket).href
const token = readFileSync(process.env.WORKSPACE_JOINT_CREDENTIAL, "utf8").trim()
const tools = new Set(["read", "edit", "write", "grep", "glob", "shell"])
const queues = new Map()

// Only transaction messages are retried. The native operation and the
// joint-bash invocation always run once, even if their HTTP reply is lost.
const unsettled = new Map()
async function call(action, data) {
  const body = JSON.stringify(data)
  for (let attempt = 0; ; attempt++) {
    let result, ok
    try {
      const response = await fetch(endpoint + "/" + action, {
        method: "POST", headers: {Authorization: "Bearer " + token, "Content-Type": "application/json"},
        body, signal: AbortSignal.timeout(75000),
      })
      if (response.status >= 500) throw new Error("Workspace service temporarily unavailable")
      ok = response.ok
      result = await response.json()
    } catch (error) {
      if (attempt >= 2) throw error
      await new Promise(resolve => setTimeout(resolve, 200 * (attempt + 1)))
      continue
    }
    if (!ok) {
      const error = new Error(result.detail?.message || "Workspace tool refused")
      error.refused = true
      throw error
    }
    return result
  }
}

async function settle(id, action) {
  unsettled.set(id.sid, {id, action})
  try {
    const response = await call(action, id)
    unsettled.delete(id.sid)
    return response
  } catch (error) {
    if (error.refused) unsettled.delete(id.sid)
    throw error
  }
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
    await ctx.shell.hook("create.before", event => { event.shell = fileURLToPath(new URL("./joint-bash",import.meta.url)) })
    await ctx.tool.hook("execute.before", event => {
      if (!tools.has(event.tool)) throw new Error("Tool unavailable in isolated workspace")
    })
    await ctx.tool.transform(editor => {
      for (const name of tools) {
        editor.update(name, tool => {
          const execute = tool.execute
          tool.execute = (input, context) => serialize(context.sessionID, async () => {
            const id = {sid: context.sessionID, call: context.id, tool: name}
            const pending = unsettled.get(id.sid)
            if (pending) await settle(pending.id, pending.action)
            let replacement, result
            try {
              const started = await call("begin", {...id, input})
              replacement = started.replacement
            } catch (error) {
              if (!error.refused) await settle(id, "abort")
              throw error
            }
            try { result = await execute(replacement ? {...input, ...replacement} : input, context) }
            catch (error) { await settle(id, "abort"); throw error }
            const {feedback} = await settle(id, "end")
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
