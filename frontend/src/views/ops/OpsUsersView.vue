<script setup lang="ts">
import AdminGuard from '@/components/config/AdminGuard.vue'
import PlatformUsers from '@/components/ops-users/PlatformUsers.vue'
</script>

<template>
  <AdminGuard show-hint>
    <PlatformUsers />
  </AdminGuard>
</template>
