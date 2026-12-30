<script setup lang="ts">
import type { ShadowReport } from '@/types/collaboration'

defineProps<{ report: ShadowReport; historical?: boolean; checked?: boolean }>()
const labels = {
  passed: '组合测试通过', failed: '组合测试未通过', pending: '等待验证',
  unavailable: '未完成验证', skipped: '未执行验证',
}
</script>

<template>
  <div class="shadow-evidence" :data-result="report.status" role="status">
    <strong v-if="report.status !== 'skipped'">{{ historical ? '裁决前' : '' }}{{ labels[report.status] }}</strong>
    {{ report.summary }}<template v-if="checked && report.status === 'skipped' && report.provider === 'platform'">（仅通过 Git 试合与语法检查）</template>
    <span v-if="report.provider && report.provider !== 'platform'"> · {{ report.provider }} · {{ report.elapsed_ms < 1000 ? report.elapsed_ms + ' 毫秒' : (report.elapsed_ms / 1000).toFixed(2) + ' 秒' }}</span>
    <p v-if="report.status === 'failed' && report.diagnosis">{{ report.diagnosis }}</p>
    <div v-if="report.cases?.length">涉及用例　{{ report.cases.join('、') }}</div>
    <details v-if="report.commands?.length">
      <summary>验证命令（{{ report.commands.length }}）</summary>
      <code v-for="(command, i) in report.commands" :key="i">{{ command }}</code>
    </details>
  </div>
</template>

<style scoped>
.shadow-evidence { font-size: 12px; line-height: 1.65; overflow-wrap: anywhere; color: var(--el-text-color-regular); }
strong { margin-right: 6px; }
[data-result="failed"] strong { color: var(--el-color-warning-dark-2, #ab6200); }
[data-result="passed"] strong { color: var(--el-color-success-dark-2, #19845e); }
summary { cursor: pointer; }
p { margin: 2px 0; }
code { display: block; }
</style>
