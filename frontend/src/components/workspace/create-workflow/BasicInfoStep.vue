<!-- Workspace creation workflow: step 1 basic info. -->
<script setup lang="ts">

export interface WorkspaceBasicInfo {
  name: string
  description: string
  // 独立模式（未关联管理项目）下手动填写的项目/产品名称，不与项目管理/产品管理数据绑定
  project_name?: string
  product_name?: string
}

const props = defineProps<{
  modelValue: WorkspaceBasicInfo
  standalone?: boolean
  previewPath?: string | null
  pathSuffixed?: boolean
  nameError?: string
}>()

const emit = defineEmits<{
  (e: 'update:modelValue', value: WorkspaceBasicInfo): void
}>()

const update = (patch: Partial<WorkspaceBasicInfo>) => {
  emit('update:modelValue', { ...props.modelValue, ...patch })
}

const onNameInput = (event: Event) => {
  update({ name: (event.target as HTMLInputElement).value })
}

const onDescriptionInput = (event: Event) => {
  update({ description: (event.target as HTMLTextAreaElement).value })
}

const onProjectNameInput = (event: Event) => {
  update({ project_name: (event.target as HTMLInputElement).value })
}

const onProductNameInput = (event: Event) => {
  update({ product_name: (event.target as HTMLInputElement).value })
}
</script>

<template>
  <div class="wf-step">
    <div class="mgmt-field">
      <label>{{ $t('workspace_create.name') }} *</label>
      <input
        :value="modelValue.name"
        type="text"
        class="mgmt-input"
        :placeholder="$t('workspace_create.name_placeholder')"
        maxlength="200"
        :aria-invalid="Boolean(nameError)"
        @input="onNameInput"
      />
      <p v-if="nameError" class="wf-path-error" role="alert">{{ nameError }}</p>
      <div v-if="previewPath" class="wf-path-preview">
        <span>{{ $t('workspace_create.path_preview') }}</span>
        <code>{{ previewPath }}</code>
        <small v-if="pathSuffixed">{{ $t('workspace_create.path_suffixed') }}</small>
      </div>
    </div>

    <div class="mgmt-field">
      <label>{{ $t('workspace_create.description') }}</label>
      <textarea
        :value="modelValue.description"
        class="mgmt-input"
        rows="2"
        @input="onDescriptionInput"
      ></textarea>
    </div>

    <template v-if="standalone">
      <div class="wf-name-grid">
        <div class="mgmt-field">
          <label>{{ $t('workspace_create.project_name') }} *</label>
          <input
            :value="modelValue.project_name || ''"
            type="text"
            class="mgmt-input"
            :placeholder="$t('workspace_create.project_name_placeholder')"
            @input="onProjectNameInput"
          />
        </div>
        <div class="mgmt-field">
          <label>{{ $t('workspace_create.product_name') }} *</label>
          <input
            :value="modelValue.product_name || ''"
            type="text"
            class="mgmt-input"
            :placeholder="$t('workspace_create.product_name_placeholder')"
            @input="onProductNameInput"
          />
        </div>
      </div>
      <p class="mgmt-hint">{{ $t('workspace_create.standalone_names_hint') }}</p>
    </template>


  </div>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.wf-step {
  display: flex;
  flex-direction: column;
  gap: 1rem;
}

.wf-name-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 0.9rem;
}

.wf-path-preview {
  display: grid;
  gap: 0.3rem;
  padding: 0.65rem 0.8rem;
  border-radius: 8px;
  background: #f2f6fc;
  color: #475569;
  font-size: 0.8rem;
  overflow-wrap: anywhere;
}
.wf-path-preview code {
  color: #1e3a5f;
}

.wf-path-error {
  margin-top: 0.3rem;
  font-size: 0.8rem;
  color: #b91c1c;
}
</style>
