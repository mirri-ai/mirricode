<!-- Chat-top banner: user enabled native tool search but this wire cannot honor it. -->
<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import Banner from '../ui/Banner.vue';
import IconButton from '../ui/IconButton.vue';
import Icon from '../ui/Icon.vue';

defineProps<{ visible: boolean }>();
const emit = defineEmits<{ dismiss: [] }>();
const { t } = useI18n();
</script>

<template>
  <div v-if="visible" class="ntsb">
    <Banner variant="warning" class="ntsb-banner">
      <span>{{ t('status.nativeToolSearchFallback') }}</span>
      <template #icon>
        <Icon name="alert-triangle" size="md" />
      </template>
    </Banner>
    <IconButton
      class="ntsb-dismiss no-drag"
      :label="t('status.nativeToolSearchDismiss')"
      @click="emit('dismiss')"
    >
      <Icon name="close" size="sm" />
    </IconButton>
  </div>
</template>

<style scoped>
.ntsb {
  display: flex;
  align-items: stretch;
  gap: 8px;
  padding: 0 12px 8px;
  flex: none;
}
.ntsb-banner {
  flex: 1;
  min-width: 0;
}
.ntsb-dismiss {
  align-self: center;
  flex: none;
}
</style>