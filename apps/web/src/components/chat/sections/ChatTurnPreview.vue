<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { BookmarkIcon, Loader2, UsersIcon } from '@/components/icons'
import UserAvatar from '@/components/user/UserAvatar.vue'
import type { ChatTurn } from '@/composables/chat/message/useChatTurnNavigation'

const props = defineProps<{
  turn: ChatTurn
  reply: string
  hasDecision: boolean
  canMarkDecision: boolean
  own: boolean
  busy: boolean
}>()
defineEmits<{ jump: []; markDecision: [] }>()
const { t, locale } = useI18n()
const name = computed(() => props.turn.author.name || t('chat.turns.member'))
const time = computed(() => new Intl.DateTimeFormat(locale.value, {
  month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit',
}).format(new Date(props.turn.created_at)))
const input = computed(() => props.turn.input_excerpt || t(
  props.turn.has_image ? 'chat.turns.image' : props.turn.is_confirmation ? 'chat.turns.confirmation' : 'chat.turns.attachment',
))
const participants = computed(() => props.turn.participants.map(member => member.name || t('chat.turns.member')).join(' · '))
</script>

<template>
  <div class="turn-preview" data-testid="chat-turn-preview">
    <button type="button" class="turn-preview-jump" :aria-label="t('chat.turns.jump')" @click="$emit('jump')">
      <span class="turn-preview-meta" :class="{ 'has-decision-action': hasDecision || canMarkDecision }">
        <UserAvatar
          size="xs"
          :user-id="turn.author.id"
          :display-name="name"
          :avatar-url="turn.author.avatar_url"
        />
        <span class="turn-preview-author">{{ name }}</span>
        <span v-if="own" class="turn-preview-self">{{ t('chat.turns.you') }}</span>
        <time class="turn-preview-time" :datetime="turn.created_at">{{ time }}</time>
      </span>
      <span v-if="turn.is_pre_input" class="turn-preview-shared">
        <span><UsersIcon />{{ t('chat.turns.pre_input') }}</span>
        <span v-if="participants" class="turn-preview-members">{{ participants }}</span>
      </span>
      <span v-else-if="turn.is_steering || turn.is_confirmation" class="turn-preview-kind">
        {{ t(turn.is_steering ? 'chat.turns.steering' : 'chat.turns.confirmation') }}
      </span>
      <span class="turn-preview-input">{{ input }}</span>
      <span class="turn-preview-reply" :class="{ 'is-empty': !reply }">
        <span v-if="reply" class="turn-preview-ai">{{ t('chat.turns.ai') }}</span>
        {{ reply || t('chat.turns.no_reply') }}
      </span>
      <span v-if="hasDecision" class="turn-preview-decision"><BookmarkIcon aria-hidden="true" />{{ t('chat.turns.decision') }}</span>
    </button>
    <span v-if="hasDecision" class="turn-preview-decision-action is-marked" aria-hidden="true">
      <BookmarkIcon />
    </span>
    <button
      v-else-if="canMarkDecision"
      type="button"
      class="turn-preview-decision-action"
      :aria-label="t('chat.decision.mark')"
      :title="t('chat.decision.mark')"
      :disabled="busy"
      @click.stop="$emit('markDecision')"
    >
      <Loader2 v-if="busy" class="spin" aria-hidden="true" />
      <BookmarkIcon v-else aria-hidden="true" />
    </button>
  </div>
</template>

<style scoped>
.turn-preview {
  position: relative;
  border: 1px solid var(--el-border-color-light);
  border-radius: 14px;
  background: var(--el-bg-color-overlay);
  color: var(--el-text-color-primary);
  box-shadow: 0 10px 25px rgba(15, 23, 42, .10), 0 2px 5px rgba(15, 23, 42, .04);
}
.turn-preview-jump {
  display: grid;
  gap: 7px;
  width: 100%;
  padding: 12px;
  border: 0;
  border-radius: inherit;
  background: transparent;
  color: inherit;
  font: inherit;
  cursor: pointer;
  text-align: start;
}
.turn-preview-jump:hover { background: var(--el-fill-color-extra-light); }
.turn-preview-meta { display: flex; align-items: center; gap: 5px; font-size: 11px; }
.turn-preview-meta.has-decision-action { padding-inline-end: 23px; }
.turn-preview-author { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 650; }
.turn-preview-self { color: var(--el-color-primary); flex-shrink: 0; }
.turn-preview-time { margin-inline-start: auto; color: var(--el-text-color-secondary); flex-shrink: 0; }
.turn-preview-input, .turn-preview-reply, .turn-preview-members {
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  overflow: hidden;
  overflow-wrap: anywhere;
}
.turn-preview-input { font-size: 13px; font-weight: 650; line-height: 1.45; }
.turn-preview-reply { -webkit-line-clamp: 3; color: var(--el-text-color-regular); font-size: 12px; line-height: 1.55; }
.turn-preview-reply.is-empty { color: var(--el-text-color-secondary); }
.turn-preview-ai { margin-inline-end: 3px; color: var(--el-text-color-secondary); font-size: 10px; font-weight: 650; }
.turn-preview-shared {
  display: grid;
  gap: 2px;
  padding: 5px 7px;
  border-radius: 7px;
  background: var(--el-color-primary-light-9);
  color: var(--el-text-color-regular);
  font-size: 11px;
}
.turn-preview-shared > span:first-child, .turn-preview-decision { display: flex; align-items: center; gap: 4px; }
.turn-preview-shared > span:first-child { font-weight: 650; color: var(--el-color-primary); }
.turn-preview-decision { color: var(--el-text-color-regular); font-size: 11px; }
.turn-preview-kind { font-size: 11px; color: var(--el-text-color-secondary); }
.turn-preview svg { width: 13px; height: 13px; flex-shrink: 0; }
.turn-preview-decision-action {
  position: absolute;
  inset-inline-end: 7px;
  top: 7px;
  display: grid;
  place-items: center;
  width: 25px;
  height: 25px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--el-text-color-secondary);
  cursor: pointer;
}
button.turn-preview-decision-action:not(:disabled):hover { background: var(--el-color-primary-light-9); color: var(--el-color-primary); }
.turn-preview-decision-action:disabled { cursor: wait; }
.turn-preview-decision-action.is-marked { color: var(--el-color-primary); cursor: default; }
.turn-preview-decision-action.is-marked svg { fill: currentColor; }
.turn-preview button:focus-visible { outline: 2px solid var(--el-color-primary); outline-offset: -2px; }
</style>
