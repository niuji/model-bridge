<template>
  <div class="providers">
    <header class="page-header">
      <div class="page-header-row">
        <ModelTypeTabs>
          <h1 class="page-title serif">供应商</h1>
        </ModelTypeTabs>
        <span v-if="!loading" class="page-count mono">{{ pad2(providers.length) }} entries</span>
      </div>
      <p class="page-subtitle mono">管理 Provider 的接入凭据、通道与模型列表</p>
    </header>

    <n-spin :show="loading">
      <div v-if="providers.length" class="provider-groups">
        <section v-for="g in providerGroups" :key="g.key" class="provider-group" :aria-label="g.label">
          <div class="provider-grid">
            <article
              v-for="(p, idx) in g.items"
              :key="p.id"
              class="provider-card"
              :class="{ disabled: !p.is_enabled, 'config-error': !!p.config_error }"
              :style="{ '--i': String(g.offset + idx) }"
              :role="p.config_error ? undefined : 'button'"
              :tabindex="p.config_error ? -1 : 0"
              @click="onCardClick(p)"
              @keydown.enter.prevent="openConfig(p)"
              @keydown.space.prevent="openConfig(p)"
            >
              <div class="card-hero">
                <div class="card-icon-well">
                  <img v-if="p.icon" :src="iconUrl(p.icon)" class="card-icon" :alt="p.name" />
                  <span v-else class="card-icon-fallback serif" aria-hidden="true">{{ (p.name || '?').charAt(0) }}</span>
                </div>
                <div class="card-hero-text">
                  <h2 class="card-name serif">{{ p.name }}</h2>
                  <div class="card-meta mono">
                    <span class="card-status-dot" :class="{ on: p.is_enabled && !p.config_error }" />
                    <span v-if="p.access_type === 'file' && !p.config_error" class="status-word">{{ p.is_enabled ? '已配置' : '未配置凭据' }}</span>
                    <span v-else class="status-word">{{ p.config_error ? '配置错误' : (p.is_enabled ? '已启用' : '已停用') }}</span>
                    <span v-if="p.access_type === 'file'" class="access-badge">用户配置</span>
                    <span v-else class="access-badge">{{ p.access_type === 'subscription' ? '订阅' : 'API Key' }}</span>
                    <span v-if="p.access_type === 'subscription'">{{ authLabel(p.auth) }}</span>
                    <span class="meta-sep">·</span>
                    <span>{{ enabledModelTotal(p) }} 模型</span>
                    <span
                      v-if="p.drift && (p.drift.new > 0 || p.drift.removed > 0)"
                      class="drift-badge mono"
                      role="button"
                      tabindex="0"
                      :title="`自上次查看：${p.drift!.new} 新增 / ${p.drift!.removed} 下架，点击查看`"
                      @click.stop="openChanges(p)"
                      @keydown.enter.prevent.stop="openChanges(p)"
                      @keydown.space.prevent.stop="openChanges(p)"
                    >
                      <span v-if="p.drift!.new" class="d-add">✚{{ p.drift!.new }}</span>
                      <span v-if="p.drift!.removed" class="d-rem">✖{{ p.drift!.removed }}</span>
                    </span>
                  </div>
                </div>
                <n-switch v-if="p.access_type !== 'file'" :value="p.is_enabled" size="small" :disabled="!!p.config_error || togglingProviders.has(p.id)" :loading="togglingProviders.has(p.id)" @update:value="(v: boolean) => quickToggle(p, v)" @click.stop />
              </div>

              <div class="card-channels">
                <div
                  v-for="ch in sortedChannels(p)"
                  :key="ch.channel_type"
                  class="channel-row"
                  :class="{ off: !ch.is_enabled }"
                >
                  <span class="ch-dot" :class="{ on: ch.is_enabled }" />
                  <span class="ch-label mono">{{ channelLabel(ch.channel_type) }}{{ p.access_type === 'file' ? ' · ' + Object.keys(p.models || {}).join(', ') : '' }}</span>
                  <span class="ch-count mono">{{ ch.model_count }}</span>
                </div>
              </div>

              <div class="card-footer">
                <a
                  v-if="p.console_url && /^https?:\/\//i.test(p.console_url)"
                  class="console-link"
                  :href="p.console_url"
                  target="_blank"
                  rel="noopener noreferrer"
                  :aria-label="`${p.name} 控制台（新标签页打开）`"
                  @click.stop
                  @keydown.stop
                >控制台 <span aria-hidden="true">↗</span></a>
                <div v-if="p.config_error || (p.access_type !== 'subscription' && p.is_enabled && p.usage)" class="card-quota">
                  <!-- 配置错误优先于余额，且只出图标：文案挂 title，避免撑开状态行 -->
                  <span v-if="p.config_error" class="quota-error" :title="`配置错误：${p.config_error}`">
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z" />
                      <line x1="12" y1="9" x2="12" y2="13" />
                      <line x1="12" y1="17" x2="12.01" y2="17" />
                    </svg>
                    <span class="sr-only">配置错误：{{ p.config_error }}</span>
                  </span>
                  <template v-else>
                    <div v-if="isCost(p)" class="quota-cost" :title="stampTitle(p)">
                      <span class="quota-cost-label mono">{{ costLabel(p) }}</span>
                      <span class="quota-value mono" :class="{ err: p.balance?.status === 'error' }">{{ p.has_cost_api_key ? (balanceText(p) || '—') : '未配置费用 Key' }}</span>
                    </div>
                    <span
                      v-else
                      class="quota-value mono"
                      :class="{ neg: balanceNegative(p), pos: balancePositive(p), err: p.balance?.status === 'error', empty: !balanceText(p) && !planChips(p).length }"
                      :title="stampTitle(p)"
                    >{{ balanceText(p) || (planChips(p).length ? '' : '—') }}</span>
                    <!-- bigmodel 等复合载荷的第二段：编码计划配额窗口，chip 形式贴在金额后 -->
                    <span v-if="planChips(p).length" class="quota-plan" :title="stampTitle(p)">
                      <span v-for="c in planChips(p)" :key="c.label" class="plan-chip" :class="{ hot: c.used_pct >= 80 }">{{ c.label }} {{ Math.round(c.used_pct) }}%</span>
                    </span>
                  </template>
                  <!-- keydown 必须 stop：卡片自身监听 Enter/Space 打开配置弹窗，
                       不拦住冒泡的话键盘按一次会既刷新额度又弹窗。 -->
                  <button
                    v-if="!p.config_error"
                    class="quota-refresh"
                    :class="{ spinning: refreshingId === p.id }"
                    :disabled="refreshingId === p.id || (isCost(p) && !p.has_cost_api_key)"
                    :aria-label="`重新查询 ${p.name} ${isCost(p) ? '费用' : '额度'}`"
                    :title="isCost(p) ? '重新查询已消费金额' : '重新查询额度'"
                    @click.stop="refreshBalance(p)"
                    @keydown.stop
                  >
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <polyline points="23,4 23,10 17,10" />
                      <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
                    </svg>
                  </button>
                </div>
                <span v-else class="card-config-hint">{{ p.access_type === 'file' ? '查看配置说明' : '配置模型' }} <span aria-hidden="true">→</span></span>
              </div>
            </article>
          </div>
        </section>
      </div>
      <div v-else-if="!loading" class="provider-empty">
        <span class="empty-mark serif">∅</span>
        <p class="mono">暂无供应商配置</p>
      </div>
    </n-spin>

    <n-modal v-model:show="showFileConfig" :title="`${fileProvider?.name} · 用户配置`" style="width: min(560px, 94vw)" preset="card">
      <p>在网关运行用户的 <code>~/.mb/providers.json</code> 中找到 <code>{{ fileProvider?.id }}</code>，直接填写以下供应商字段。</p>
      <pre class="file-example">"app_id": "&lt;AppId&gt;",
"kid": "&lt;Kid&gt;",
"auth_url": "&lt;Peta querykey 完整地址&gt;",
"peta_token": "&lt;Peta Token&gt;",
"herald_token": "&lt;Herald Token&gt;"</pre>
      <p>仅允许网关运行用户读取此文件。重启网关后，所有有效的 System One 密钥都可以使用这组凭据调用 <code>{{ Object.keys(fileProvider?.models || {}).join(', ') }}</code>。</p>
      <p v-if="fileProvider?.adapter === 'peta'">网关需要能访问 Peta 认证服务和模型服务。</p>
    </n-modal>

    <n-modal
      :show="showConfig"
      :style="{ width: systemOne ? '760px' : 'min(960px, 96vw)' }"
      preset="card"
      class="config-modal"
      :mask-closable="false"
      :close-on-esc="false"
      @close="requestCloseConfig"
    >
      <template #header>
        <div class="modal-header-hero">
          <div class="card-icon-well">
            <img v-if="editProvider?.icon" :src="iconUrl(editProvider?.icon ?? '')" class="card-icon" :alt="editProvider?.name || ''" />
            <span v-else class="card-icon-fallback serif" aria-hidden="true">{{ (editProvider?.name || '?').charAt(0) }}</span>
          </div>
          <span class="modal-header-name serif">{{ editProvider?.name }}</span>
          <span class="modal-header-suffix mono">{{ systemOne ? '决策模型' : '大模型' }}配置</span>
        </div>
      </template>
      <div v-if="editProvider" class="config-shell">
        <n-form label-placement="left" label-width="auto">
          <div class="config-block">
            <div class="block-header">
              <div>
                <div class="section-label">基础配置</div>
              </div>
            </div>
            <div v-if="isSubscription" class="subscription-auth">
              <div>{{ authLabel(editProvider.auth) }}<span v-if="editProvider.auth?.account_label"> · {{ editProvider.auth.account_label }}</span></div>
              <p class="sync-tip">停用会保留登录；退出会清除本地凭据并停止后续请求。</p>
              <p v-if="editProvider.auth?.login_available === false" class="auth-error">请先配置 database.encryption_key，再登录订阅账号。</p>
              <n-space>
                <n-button :loading="loginStarting" :disabled="!!loginSession || accountBusy || saving || fetching || editProvider.auth?.login_available === false" @click="startLogin">{{ editProvider.auth?.status === 'unconfigured' || !editProvider.auth ? '登录订阅账号' : '重新登录' }}</n-button>
                <n-button v-if="editProvider.auth && editProvider.auth.status !== 'unconfigured'" :loading="accountBusy" :disabled="loginStarting || saving || fetching" @click="logoutSubscription">退出账号</n-button>
              </n-space>
              <div v-if="loginSession" class="login-progress">
                <p role="status">{{ loginStatus === 'exchanging' ? '正在完成授权…' : '等待浏览器授权，请在 10 分钟内完成。' }}</p>
                <n-space>
                  <a :href="loginSession.authorization_url" target="_blank" rel="noopener noreferrer">打开授权页面 ↗</a>
                  <n-button size="small" @click="cancelLogin()">取消登录</n-button>
                </n-space>
                <p class="sync-tip">远程浏览器无法自动回调时，请复制地址栏中的完整回调 URL 并粘贴到下方。</p>
                <n-input v-model:value="callbackUrl" type="textarea" :rows="2" placeholder="http://localhost:1455/auth/callback?..." aria-label="完整回调 URL" :input-props="{ autocomplete: 'off', spellcheck: false }" />
                <n-button size="small" :loading="callbackBusy" :disabled="!callbackUrl.trim() || loginStatus === 'exchanging'" @click="submitCallback">提交回调</n-button>
              </div>
              <p v-if="loginNotice" role="status" class="sync-tip">{{ loginNotice }}</p>
            </div>
            <n-form-item v-else label="API Key">
              <div class="api-key-row">
                <n-input v-model:value="form.api_key" :type="showApiKey ? 'text' : 'password'" placeholder="sk-..." class="mono api-key-input">
                  <template #suffix>
                    <button
                      type="button"
                      class="api-key-visibility-btn"
                      :aria-label="showApiKey ? '隐藏 API Key' : '显示 API Key'"
                      @click="showApiKey = !showApiKey"
                    >
                      <svg v-if="!showApiKey" xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <path d="M17.94 17.94A10.94 10.94 0 0 1 12 20c-7 0-11-8-11-8a21.76 21.76 0 0 1 5.06-6.94" />
                        <path d="M9.9 4.24A10.94 10.94 0 0 1 12 4c7 0 11 8 11 8a21.76 21.76 0 0 1-4.31 5.14" />
                        <path d="M14.12 14.12a3 3 0 1 1-4.24-4.24" />
                        <line x1="1" y1="1" x2="23" y2="23" />
                      </svg>
                      <svg v-else xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8S1 12 1 12z" />
                        <circle cx="12" cy="12" r="3" />
                      </svg>
                    </button>
                  </template>
                </n-input>
              </div>
            </n-form-item>
            <template v-if="supportsWorkspace">
              <n-form-item :label="needsWorkspace ? 'Workspace ID' : '费用查询工作区'">
                <n-input v-model:value="form.workspace_id" :placeholder="needsWorkspace ? '百炼业务空间 ID' : '可选，wrkspc_...'" class="mono" />
              </n-form-item>
            </template>
          </div>

          <div class="config-block">
            <div class="block-header">
              <div>
                <div class="section-label">通道配置</div>
              </div>
            </div>
            <div v-for="(ch, i) in form.channels" :key="ch.channel_type" class="channel-row-card">
              <div class="channel-row-main">
                <span class="channel-type-label mono">{{ channelLabel(ch.channel_type) }}</span>
                <n-input
                  v-model:value="form.channels[i].base_url"
                  size="small"
                  readonly
                  class="mono channel-url-input"
                  title="base_url 由配置文件决定，不可在此修改"
                />
              </div>
              <n-switch v-model:value="form.channels[i].is_enabled" size="small" />
            </div>
          </div>

          <div class="config-block">
            <div class="block-header model-block-header">
              <div>
                <div class="section-label">模型列表</div>
              </div>
              <n-space :size="8">
                <n-button
                  v-if="isSubscription || selectedChannelDef?.models_endpoint"
                  size="small"
                  secondary
                  type="success"
                  @click="fetchModels"
                  :loading="fetching"
                  :disabled="isSubscription && (editProvider.auth?.status !== 'authorized' || !!loginSession || loginStarting)"
                  class="sync-btn mono"
                >
                  <template #icon>
                    <svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                      <polyline points="23,4 23,10 17,10" />
                      <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
                    </svg>
                  </template>
                  同步
                </n-button>
                <n-button size="small" dashed @click="addModelRow" class="add-model-toolbar-btn mono">添加</n-button>
              </n-space>
            </div>
            <div class="channel-tabs">
              <button
                v-for="ch in form.channels"
                :key="ch.channel_type"
                type="button"
                class="channel-tab mono"
                :class="{ active: ch.channel_type === selectedChannel, off: !ch.is_enabled }"
                @click="selectedChannel = ch.channel_type"
              >
                <span>{{ channelLabel(ch.channel_type) }}</span>
                <span class="channel-tab-count">{{ channelModelCount(ch.channel_type) }}</span>
              </button>
            </div>
            <div class="model-toolbar">
              <span class="model-count-tip mono">{{ activeModelCount }} 条映射</span>
              <span v-if="isSubscription || selectedChannelDef?.models_endpoint" class="sync-tip">从该通道 API 拉取模型并生成差异</span>
              <span v-else class="sync-tip">该通道未配置 models_endpoint，仅可手动添加</span>
            </div>
            <div class="model-table" :class="{ 'with-limits': !systemOne }">
              <div class="model-table-header mono">
                <span>别名</span>
                <span>上游模型 / 展示名</span>
                <span v-if="!systemOne">上下文 (tokens)</span>
                <span v-if="!systemOne">最大输出 (tokens)</span>
                <span>操作</span>
              </div>
              <div class="model-list">
                <div v-for="(m, i) in visibleModels" :key="i" class="model-row">
                  <n-input v-model:value="visibleModels[i].model_id" size="small" placeholder="例如 glm-5.2" class="mono model-id-input" />
                  <n-input v-model:value="visibleModels[i].model_name" size="small" placeholder="例如 glm-5.2 ($1.0/$3.5)" class="mono model-name-input" />
                  <template v-if="!systemOne">
                    <n-input-number v-model:value="m.context_length" size="small" placeholder="上下文" :min="1" :precision="0" :show-button="false" :input-props="{ 'aria-label': '上下文' }" />
                    <n-input-number v-model:value="m.max_output_tokens" size="small" placeholder="最大输出" :min="1" :precision="0" :show-button="false" :input-props="{ 'aria-label': '最大输出' }" />
                  </template>
                  <n-button size="small" type="error" tertiary @click="removeModelRow(i)" class="remove-btn mono">删除</n-button>
                </div>
                <div v-if="visibleModels.length === 0" class="model-empty">该通道还没有模型映射，点击「添加」或「同步」开始配置。</div>
              </div>
            </div>
          </div>
        </n-form>
      </div>
      <template #footer>
        <n-space justify="space-between" align="center">
          <span class="dirty-tip mono" :class="{ active: isDirty }">{{ isDirty ? '有未保存变更' : '暂无变更' }}</span>
          <n-space justify="end">
            <n-button @click="requestCloseConfig">取消</n-button>
            <n-button type="primary" @click="handleSave" :loading="saving" :disabled="!isDirty || !!loginSession || loginStarting || accountBusy">保存</n-button>
          </n-space>
        </n-space>
      </template>
    </n-modal>

    <n-modal v-model:show="showSync" title="同步差异" style="width: min(660px, 96vw)" preset="card" class="sync-modal">
      <div v-if="diffResult.added.length" class="diff-section added-models" :class="{ 'with-capacity': !systemOne }">
        <div class="diff-group-label added">
          <n-checkbox :checked="allChecked(diffResult.added)" :indeterminate="someChecked(diffResult.added)" @update:checked="(v) => toggleAll(diffResult.added, v)" />
          <span>新增 ({{ diffResult.added.length }})</span>
          <template v-if="!systemOne">
            <span class="capacity">上下文</span>
            <span class="capacity">最大输出</span>
          </template>
        </div>
        <div v-for="m in diffResult.added" :key="m.model_id" class="diff-row">
          <n-checkbox v-model:checked="m.checked" />
          <span class="mono added-id" :title="m.model_id">{{ m.model_id }}</span>
          <template v-if="!systemOne">
            <span class="capacity" :class="{ unknown: m.context_length == null }">{{ m.context_length?.toLocaleString('en-US') ?? '未提供' }}</span>
            <span class="capacity" :class="{ unknown: m.max_output_tokens == null }">{{ m.max_output_tokens?.toLocaleString('en-US') ?? '未提供' }}</span>
          </template>
        </div>
      </div>
      <div v-if="diffResult.changed.length" class="diff-section">
        <div class="diff-group-label changed">
          <n-checkbox :checked="allChecked(diffResult.changed)" :indeterminate="someChecked(diffResult.changed)" @update:checked="(v) => toggleAll(diffResult.changed, v)" />
          <span>变更 ({{ diffResult.changed.length }})</span>
        </div>
        <div v-for="item in diffResult.changed" :key="item.model_id + ':' + item.field" class="diff-row">
          <n-checkbox v-model:checked="item.checked" />
          <span class="mono model-change">{{ item.model_id }} · {{ fieldLabels[item.field] }} {{ item.before ?? '未设置' }} → {{ item.after }}</span>
        </div>
      </div>
      <div v-if="diffResult.removed.length" class="diff-section">
        <div class="diff-group-label removed"><n-checkbox :checked="allChecked(diffResult.removed)" :indeterminate="someChecked(diffResult.removed)" @update:checked="(v) => toggleAll(diffResult.removed, v)" /><span>✖ 删除 ({{ diffResult.removed.length }})</span></div>
        <div v-for="(m, i) in diffResult.removed" :key="'r' + i" class="diff-row"><n-checkbox v-model:checked="diffResult.removed[i].checked" /><span class="mono">{{ m.model_name }}</span></div>
      </div>
      <template #footer><n-space justify="end"><n-button @click="showSync = false">取消</n-button><n-button type="primary" @click="applyDiff">应用选中</n-button></n-space></template>
    </n-modal>

    <n-modal v-model:show="showCloseConfirm" title="确认关闭" style="width: 420px" preset="card" class="confirm-modal">
      <div class="confirm-body">有未保存变更，确认关闭？</div>
      <template #footer>
        <n-space justify="end">
          <n-button @click="showCloseConfirm = false">继续编辑</n-button>
          <n-button class="confirm-close-btn" @click="confirmCloseConfig">确认关闭</n-button>
        </n-space>
      </template>
    </n-modal>

    <n-modal
      v-model:show="showChanges"
      :title="`${changesProvider?.name} · 上游变更`"
      style="width: 560px"
      preset="card"
      class="changes-modal"
    >
      <n-spin :show="changesLoading">
        <div v-if="!changesData.length" class="changes-empty mono">自上次查看以来无变化</div>
        <div v-for="ch in changesData" :key="ch.channel_type" class="changes-channel">
          <div class="changes-channel-label mono">{{ channelLabel(ch.channel_type) }}</div>
          <div v-if="ch.added.length" class="changes-group added">
            <span class="changes-group-label">✚ 新增 ({{ ch.added.length }})</span>
            <div v-for="(m, i) in ch.added" :key="'a' + i" class="changes-row mono">{{ m.model_id }}</div>
          </div>
          <div v-if="ch.removed.length" class="changes-group removed">
            <span class="changes-group-label">✖ 下架 ({{ ch.removed.length }})</span>
            <div v-for="(m, i) in ch.removed" :key="'r' + i" class="changes-row mono">{{ m.model_id }}</div>
          </div>
        </div>
      </n-spin>
      <template #footer>
        <n-space justify="end"><n-button @click="showChanges = false">关闭</n-button></n-space>
      </template>
    </n-modal>
  </div>
</template>

<script setup lang="ts">
import { fieldLabels, modelChanges, type ModelChange, type ModelForm } from '../utils/modelChanges'
import ModelTypeTabs from '../components/ModelTypeTabs.vue'
import { computed, onMounted, onBeforeUnmount, ref, watch } from 'vue'
import { adminRequest, errorMessage, iconUrl } from '../api'
import { NButton, NCheckbox, NForm, NFormItem, NInput, NInputNumber, NModal, NSpace, NSpin, NSwitch, useMessage } from 'naive-ui'

const props = defineProps<{ systemOne?: boolean }>()
const message = useMessage()
const API_BASE = '/api/admin'

interface ChannelInfo { channel_type: string; base_url: string; models_endpoint?: string; is_enabled: boolean; model_count: number }
interface DriftSummary { new: number; removed: number }
interface Balance { adapter: string; status: string; data?: Record<string, any> | null; error_msg?: string | null; fetched_at: string }
interface UsageDef { adapter: string; params?: Record<string, any>; result?: string; display?: string }
interface AuthSummary { status: 'authorized' | 'reauth_required' | 'unconfigured'; account_label?: string; login_available?: boolean }
interface ProviderAccess { access_type?: 'api_key' | 'subscription' | 'file'; adapter?: string; auth?: AuthSummary }
interface ProviderSummary extends ProviderAccess { models?: Record<string, string>; console_url?: string; has_cost_api_key: boolean; id: string; name: string; icon?: string; is_enabled: boolean; channels: ChannelInfo[]; drift?: DriftSummary; usage?: UsageDef; balance?: Balance | null; config_error?: string }
interface ChangeEntry { model_id: string; model_name: string }
interface ChannelChange { channel_type: string; added: ChangeEntry[]; removed: ChangeEntry[] }
interface ProviderModel extends ModelForm { id: string; provider_id: string; channel_type: string }
interface ProviderDetail extends ProviderAccess { workspace_id: string; has_cost_api_key: boolean; id: string; name: string; icon?: string; api_key: string; is_enabled: boolean; channels: ChannelInfo[]; models: ProviderModel[] }
interface DiffItem extends ModelForm { checked: boolean }
interface DiffResult { added: DiffItem[]; removed: DiffItem[]; changed: ModelChange[] }
interface ChannelForm { channel_type: string; base_url: string; models_endpoint?: string; is_enabled: boolean }
interface FormState { workspace_id: string; api_key: string; is_enabled: boolean; channels: ChannelForm[]; modelsByChannel: Record<string, ModelForm[]> }

const providers = ref<ProviderSummary[]>([])
const loading = ref(false)
const showConfig = ref(false)
const showFileConfig = ref(false)
const fileProvider = ref<ProviderSummary | null>(null)
const editProvider = ref<ProviderDetail | null>(null)
const saving = ref(false)
const togglingProviders = ref(new Set<string>())
const fetching = ref(false)
const showSync = ref(false)
const showCloseConfirm = ref(false)
const showApiKey = ref(false)
const initialSnapshot = ref('')
const diffResult = ref<DiffResult>({ added: [], removed: [], changed: [] })
const showChanges = ref(false)
const changesProvider = ref<ProviderSummary | null>(null)
const changesData = ref<ChannelChange[]>([])
const changesLoading = ref(false)
const form = ref<FormState>({ workspace_id: '', api_key: '', is_enabled: false, channels: [], modelsByChannel: {} })
const selectedChannel = ref('')
const refreshingId = ref<string | null>(null)

interface LoginSession { session_id: string; authorization_url: string; expires_at: number; providerId: string }
const loginSession = ref<LoginSession | null>(null)
const loginStarting = ref(false)
const loginStatus = ref('')
const loginNotice = ref('')
const callbackUrl = ref('')
const callbackBusy = ref(false)
const accountBusy = ref(false)
let loginTimer: ReturnType<typeof setTimeout> | undefined
let loginGeneration = 0

function authLabel(auth?: AuthSummary): string {
  return auth?.status === 'authorized' ? '已登录' : auth?.status === 'reauth_required' ? '需要重新登录' : '未登录'
}

function sessionPath(session: LoginSession): string {
  return `/providers/${session.providerId}/subscription/login/${encodeURIComponent(session.session_id)}`
}

function clearLogin() {
  loginGeneration++
  clearTimeout(loginTimer)
  loginSession.value = null
  callbackUrl.value = ''
  loginStatus.value = ''
}

async function cancelLogin() {
  const session = loginSession.value
  clearLogin()
  if (!session) return
  try {
    await adminRequest(sessionPath(session), { method: 'DELETE', keepalive: true })
  } catch (error) {
    message.error(errorMessage(error, '取消登录失败，会话将在到期后失效'))
  }
}

async function refreshSubscription(providerId: string, reloadModels = false) {
  const detail: ProviderDetail = await (await adminRequest(`/providers/${providerId}`)).json()
  if (showConfig.value && editProvider.value?.id === providerId) {
    editProvider.value.auth = detail.auth
    // 登录后以服务端选择为准，避免更换账号后把旧账号模型重新保存。
    if (reloadModels) {
      const models: Record<string, ModelForm[]> = {}
      for (const channel of detail.channels) models[channel.channel_type] = []
      for (const model of detail.models) (models[model.channel_type] ||= []).push(modelForm(model))
      form.value.modelsByChannel = models
      const baseline = JSON.parse(initialSnapshot.value)
      baseline.models = flattenModels(form.value)
      initialSnapshot.value = JSON.stringify(baseline)
      showSync.value = false
      diffResult.value = { added: [], removed: [], changed: [] }
    }
  }
  await loadProviders()
}

async function pollLogin(session: LoginSession, generation: number) {
  if (generation !== loginGeneration) return
  try {
    const result = await (await adminRequest(sessionPath(session))).json()
    if (generation !== loginGeneration) return
    loginStatus.value = result.status
    if (result.status === 'pending' || result.status === 'exchanging') {
      if (Date.now() >= session.expires_at * 1000) {
        loginNotice.value = '登录已超时，请重新登录。'
        await cancelLogin()
      } else {
        loginTimer = setTimeout(() => void pollLogin(session, generation), 1500)
      }
      return
    }
    clearLogin()
    const labels: Record<string, string> = { succeeded: '登录成功，请同步并选择模型，保存后启用。', failed: '登录失败，请重试。', cancelled: '登录已取消。', expired: '登录已超时，请重新登录。' }
    loginNotice.value = result.message || labels[result.status] || '登录状态异常，请重试。'
    if (result.status === 'succeeded') {
      accountBusy.value = true
      form.value.modelsByChannel = {}
      showSync.value = false
      try {
        await refreshSubscription(session.providerId, true)
      } catch (error) {
        loginNotice.value = errorMessage(error, '登录已完成，但读取账号失败，请关闭并重新打开配置')
      } finally {
        accountBusy.value = false
      }
    }
  } catch (error) {
    if (generation !== loginGeneration) return
    loginNotice.value = errorMessage(error, '获取登录状态失败，请重新登录')
    await cancelLogin()
  }
}

async function startLogin() {
  const providerId = editProvider.value?.id
  if (!providerId || loginStarting.value || loginSession.value) return
  loginStarting.value = true
  loginNotice.value = ''
  const generation = ++loginGeneration
  try {
    const data = await (await adminRequest(`/providers/${providerId}/subscription/login`, { method: 'POST' })).json()
    const session: LoginSession = { ...data, providerId }
    // 创建请求返回前也可能关闭弹窗；仍需撤销服务端新建的会话。
    if (generation !== loginGeneration || !showConfig.value) {
      await adminRequest(sessionPath(session), { method: 'DELETE', keepalive: true })
      return
    }
    loginSession.value = session
    loginStatus.value = 'pending'
    window.open(session.authorization_url, '_blank', 'noopener,noreferrer')
    void pollLogin(session, generation)
  } catch (error) {
    loginNotice.value = errorMessage(error, '启动登录失败')
  } finally {
    loginStarting.value = false
  }
}

async function submitCallback() {
  const session = loginSession.value
  if (!session || callbackBusy.value) return
  callbackBusy.value = true
  const url = callbackUrl.value.trim()
  callbackUrl.value = ''
  try {
    await adminRequest(`${sessionPath(session)}/callback`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ url })
    })
  } catch (error) {
    loginNotice.value = errorMessage(error, '提交回调失败')
  } finally {
    callbackBusy.value = false
  }
}

async function logoutSubscription() {
  const providerId = editProvider.value?.id
  if (!providerId || accountBusy.value) return
  accountBusy.value = true
  try {
    await cancelLogin()
    await adminRequest(`/providers/${providerId}/subscription/account`, { method: 'DELETE' })
    loginNotice.value = '已退出，本地凭据已清除。'
    await refreshSubscription(providerId)
  } catch (error) {
    message.error(errorMessage(error, '退出失败'))
  } finally {
    accountBusy.value = false
  }
}

onBeforeUnmount(() => { void cancelLogin() })

const CHANNEL_LABELS: Record<string, string> = { openai_chat: 'OpenAI Chat', openai_responses: 'OpenAI Responses', anthropic: 'Anthropic', system_one: 'System One' }

const isSubscription = computed(() => editProvider.value?.access_type === 'subscription')
const needsWorkspace = computed(() => editProvider.value?.channels.some(
  channel => channel.channel_type === 'system_one' && channel.base_url.includes('{workspace_id}')
))
const supportsWorkspace = computed(() => !isSubscription.value && (
  needsWorkspace.value || providers.value.some(p => p.id === editProvider.value?.id && isCost(p))
))

const selectedChannelDef = computed(() => form.value.channels.find(c => c.channel_type === selectedChannel.value))
const visibleModels = computed(() => form.value.modelsByChannel[selectedChannel.value] || [])
const activeModelCount = computed(() => visibleModels.value.filter(m => m.model_id.trim()).length)
const isDirty = computed(() => snapshotForm(form.value) !== initialSnapshot.value)

function channelLabel(type: string): string { return CHANNEL_LABELS[type] || type }
function normId(s: string): string { return s.trim().toLowerCase() }
function channelModelCount(type: string): number { return (form.value.modelsByChannel[type] || []).filter(m => m.model_id.trim()).length }
function pad2(n: number): string { return String(n).padStart(2, '0') }
function enabledModelTotal(p: ProviderSummary): number { return p.channels.filter(c => c.is_enabled).reduce((s, c) => s + (c.model_count || 0), 0) }
function sortedChannels(p: ProviderSummary): ChannelInfo[] { return [...p.channels].sort((a, b) => a.channel_type.localeCompare(b.channel_type)) }

// 卡片按状态分区（配置错误 → 启用 → 停用），组内沿用 loadProviders 的名称序。
// offset 让入场动画的 stagger 跨组连续，否则后一组的首卡会比前一组的尾卡先出现。
const GROUP_DEFS: { key: 'error' | 'enabled' | 'disabled'; label: string }[] = [
  { key: 'error', label: '配置错误' },
  { key: 'enabled', label: '启用' },
  { key: 'disabled', label: '停用' }
]

function groupKeyOf(p: ProviderSummary): 'error' | 'enabled' | 'disabled' {
  return p.config_error ? 'error' : p.is_enabled ? 'enabled' : 'disabled'
}

const providerGroups = computed(() => {
  const out: { key: string; label: string; items: ProviderSummary[]; offset: number }[] = []
  let offset = 0
  for (const g of GROUP_DEFS) {
    const items = providers.value.filter(p => groupKeyOf(p) === g.key)
    if (!items.length) continue
    out.push({ ...g, items, offset })
    offset += items.length
  }
  return out
})

// 前端渲染与后端 adapter 注册表一一对应：各家载荷字段不同，按 adapter 分发。
// usage.display 是通用模板逃生门，优先于内置 adapter 的硬编码渲染。
function isCost(p: ProviderSummary): boolean { return p.usage?.adapter === 'anthropic_cost' }

function costLabel(p: ProviderSummary): string {
  const data = p.balance?.data
  const month = new Date().toISOString().slice(0, 7)
  const period = data?.period && data.period !== month ? data.period : '本月'
  const scope = data ? (data.scope === 'workspace' ? '工作区' : '组织') : ''
  return `${period}已消费 · UTC${scope ? ` · ${scope}` : ''}`
}

function balanceText(p: ProviderSummary): string {
  const d = p.balance?.data
  if (!d) return ''
  const display = p.usage?.display
  if (display) return resolveTemplate(display, d)
  switch (p.balance!.adapter) {
    case 'anthropic_cost': return typeof d.cost_usd === 'number' ? `$${d.cost_usd.toFixed(2)}` : ''
    case 'deepseek': return `¥${Number(d.total_balance).toFixed(2)}`
    case 'openrouter': return `$${(Number(d.total_credits) - Number(d.total_usage)).toFixed(2)}`
    case 'bigmodel': {
      const v = d.wallet?.available_balance
      // 钱包段缺失（账号无按量钱包或探测失败）时交给配额 chips，不显示占位
      return typeof v === 'number' ? `¥${v.toFixed(2)}` : ''
    }
    case 'volcengine': {
      const v = d.balance?.available
      // 余额段缺失（探测失败）时交给配额 chips，不显示占位
      return typeof v === 'number' ? `¥${v.toFixed(2)}` : ''
    }
    default: return '—'
  }
}

interface PlanWindow { label: string; used_pct: number; resets_at: number | null }

// 复合载荷第二段（如 bigmodel 的 Coding Plan 窗口）：data.plan 存在即渲染 chips，
// 与 adapter 名解耦——载荷里有就算。失败快照沿用旧 data，所以 status=error 也照常显示。
function planChips(p: ProviderSummary): PlanWindow[] {
  const arr = p.balance?.data?.plan
  return Array.isArray(arr) ? arr.filter((x: PlanWindow) => x && typeof x.used_pct === 'number') : []
}

// 负数（透支）判定：剥掉货币符号与前导空白后看负号；模板渲染的非金额文本视为非负。
function balanceNegative(p: ProviderSummary): boolean {
  return /^[-−]/.test(balanceText(p).replace(/^[$¥€£]\s*/, ''))
}

// 正数判定：剥掉货币符号后是有限正数才着色；非金额文本（模板渲染的说明文字）不着色。
function balancePositive(p: ProviderSummary): boolean {
  if (p.balance?.status !== 'ok') return false
  const n = Number(balanceText(p).replace(/^[$¥€£]\s*/, ''))
  return Number.isFinite(n) && n > 0
}

// 通用模板解析：{path} 占位符按点路径取 data 值并字符串化；也支持 {a - b} 这类两操作数
// 数值运算（+ - * /，结果保留 2 位小数，对齐 openrouter 的 toFixed(2) 约定）。
// 未命中/无法解析保留原占位符（暴露配置错误）。
function resolveTemplate(tpl: string, data: Record<string, any>): string {
  return tpl.replace(/\{([^{}]+)\}/g, (m, expr: string) => {
    const v = evalTemplateExpr(expr.trim(), data)
    if (v === undefined || v === null) return m
    if (typeof v === 'object') return JSON.stringify(v)
    return String(v)
  })
}

function resolvePath(path: string, data: Record<string, any>): any {
  return path.split('.').reduce((acc: any, k: string) => (acc && typeof acc === 'object' ? acc[k] : undefined), data)
}

// {expr} 取值：纯点路径原样返回；`a op b`（op ∈ + - * /）按数值运算并保留 2 位小数。
function evalTemplateExpr(expr: string, data: Record<string, any>): any {
  const m = expr.match(/^([\w.]+)\s*([+\-*/])\s*([\w.]+)$/)
  if (!m) return resolvePath(expr, data)
  const a = Number(resolvePath(m[1], data))
  const b = Number(resolvePath(m[3], data))
  if (Number.isNaN(a) || Number.isNaN(b)) return undefined
  const r = m[2] === '+' ? a + b : m[2] === '-' ? a - b : m[2] === '*' ? a * b : a / b
  return r.toFixed(2)
}

// 探测失败时后端保留上次成功的 data，所以数值照常显示、由数字本身标警告色——
// 把「失败」画成没有数值会丢掉唯一可用的额度信息。
function stampTitle(p: ProviderSummary): string {
  if (isCost(p) && !p.has_cost_api_key) return '费用查询未启用'
  if (!p.balance) return isCost(p) ? '尚未查询过费用' : '尚未查询过额度'
  const at = Date.parse(p.balance.fetched_at)
  const detail = isCost(p) ? costDetail(p) : (bigmodelDetail(p) || volcengineDetail(p))
  const abs = Number.isNaN(at) ? p.balance.fetched_at : new Date(at).toLocaleString('zh-CN', { hour12: false })
  if (p.balance.status === 'error') {
    const why = p.balance.error_msg || '上游未返回结果'
    return p.balance.data
      ? `更新于 ${abs}${detail}\n最近查询失败：${why}`
      : `暂无有效${isCost(p) ? '费用' : '余额'}\n查询失败：${why}`
  }
  return `更新于 ${abs}${detail}`
}

function costDetail(p: ProviderSummary): string {
  const d = p.balance?.data
  if (!d) return ''
  return `\n统计月份：${d.period}（UTC）\n范围：${d.scope === 'workspace' ? d.workspace_id : '整个组织'}\n已消费金额，非剩余余额；上游费用可能延迟，Priority Tier 费用不包含在内。`
}

// bigmodel 载荷是 {wallet, plan} 复合体，卡片单行放不下，明细挂 tooltip。
function bigmodelDetail(p: ProviderSummary): string {
  const d = p.balance?.data
  if (!d || p.balance?.adapter !== 'bigmodel') return ''
  const parts: string[] = []
  const money = (v: unknown) => (typeof v === 'number' ? `¥${v.toFixed(2)}` : '—')
  const w = d.wallet
  if (w) parts.push(`可用 ${money(w.available_balance)} · 充值 ${money(w.recharge_amount)} · 赠送 ${money(w.give_amount)} · 累计消费 ${money(w.total_spend_amount)}`)
  for (const c of planChips(p)) {
    const reset = c.resets_at ? new Date(c.resets_at * 1000).toLocaleString('zh-CN', { hour12: false }) : '—'
    parts.push(`${c.label} 已用 ${Math.round(c.used_pct)}%（${reset} 重置）`)
  }
  return parts.length ? `\n${parts.join('\n')}` : ''
}

// volcengine 载荷是 {balance, plan_source, plan} 复合体，明细挂 tooltip（同 bigmodel 模式）。
function volcengineDetail(p: ProviderSummary): string {
  const d = p.balance?.data
  if (!d || p.balance?.adapter !== 'volcengine') return ''
  const parts: string[] = []
  const money = (v: unknown) => (typeof v === 'number' ? `¥${v.toFixed(2)}` : '—')
  const b = d.balance
  if (b) parts.push(`可用 ${money(b.available)} · 现金 ${money(b.cash)} · 冻结 ${money(b.frozen)} · 欠费 ${money(b.arrears)} · 信控 ${money(b.credit_limit)}`)
  const source = d.plan_source === 'agent_plan' ? 'Agent Plan' : d.plan_source === 'coding_plan' ? 'Coding Plan' : ''
  for (const c of planChips(p)) {
    const reset = c.resets_at ? new Date(c.resets_at * 1000).toLocaleString('zh-CN', { hour12: false }) : '—'
    parts.push(`${source} ${c.label} 已用 ${Math.round(c.used_pct)}%（${reset} 重置）`.trim())
  }
  return parts.length ? `\n${parts.join('\n')}` : ''
}

async function refreshBalance(p: ProviderSummary) {
  refreshingId.value = p.id
  try {
    const res = await fetch(`${API_BASE}/providers/${p.id}/balance/refresh`, { method: 'POST' })
    const body = await res.json()
    if (!res.ok) { message.error(body.error || '查询费用或余额失败'); return }
    p.balance = body
  } catch {
    message.error('查询费用或余额失败')
  } finally {
    refreshingId.value = null
  }
}

function modelForm(m: ModelForm): ModelForm {
  return { model_id: m.model_id, model_name: m.model_name || m.model_id,
    context_length: m.context_length ?? null, max_output_tokens: m.max_output_tokens ?? null }
}

function flattenModels(state: FormState) {
  const out: (ModelForm & { channel_type: string })[] = []
  for (const [ct, arr] of Object.entries(state.modelsByChannel)) {
    for (const m of arr) {
      if (m.model_id.trim()) out.push({ ...modelForm(m), channel_type: ct, model_id: m.model_id.trim(), model_name: m.model_name.trim() || m.model_id.trim() })
    }
  }
  out.sort((a, b) => a.channel_type.localeCompare(b.channel_type) || a.model_id.localeCompare(b.model_id))
  return out
}

function snapshotForm(state: FormState): string {
  return JSON.stringify({
    api_key: state.api_key.trim(),
    workspace_id: state.workspace_id.trim(),
    is_enabled: state.is_enabled,
    channels: state.channels.map(c => ({ channel_type: c.channel_type, base_url: c.base_url.trim(), is_enabled: c.is_enabled })),
    models: flattenModels(state)
  })
}

async function loadProviders() {
  loading.value = true
  try {
    const list: ProviderSummary[] = await (await adminRequest('/providers')).json()
    providers.value = list.filter(provider => props.systemOne
      ? provider.channels.some(channel => channel.channel_type === 'system_one')
      : !provider.channels.length || provider.channels.some(channel => channel.channel_type !== 'system_one'))
      .sort((a, b) => a.name.localeCompare(b.name))
  } catch (error) {
    message.error(errorMessage(error, '加载供应商失败'))
  } finally {
    loading.value = false
  }
}

// 拖动选择文字时 mousedown/mouseup 落在同一卡片上，click 照常触发；
// click 时存在非空选区即视为拖选，不弹配置窗（键盘 Enter/Space 不经过此判断）。
function onCardClick(p: ProviderSummary) {
  if (window.getSelection()?.toString()) return
  openConfig(p)
}

async function openConfig(summary: ProviderSummary) {
  // 唯一收口：卡片 click 与 Enter/Space 三个入口都走这里，声明层报错的 provider 不开详情
  if (summary.config_error) return
  if (summary.access_type === 'file') {
    fileProvider.value = summary
    showFileConfig.value = true
    return
  }
  const res = await fetch(`${API_BASE}/providers/${summary.id}`)
  editProvider.value = await res.json()
  const p = editProvider.value!
  const modelsByChannel: Record<string, ModelForm[]> = {}
  for (const ch of p.channels) modelsByChannel[ch.channel_type] = []
  for (const m of p.models) {
    const ct = m.channel_type
    if (!modelsByChannel[ct]) modelsByChannel[ct] = []
    modelsByChannel[ct].push(modelForm(m))
  }
  form.value = {
    api_key: p.api_key || '',
    workspace_id: p.workspace_id || '',
    is_enabled: p.is_enabled,
    channels: p.channels.map(c => ({ channel_type: c.channel_type, base_url: c.base_url, models_endpoint: c.models_endpoint, is_enabled: c.is_enabled })).sort((a, b) => a.channel_type.localeCompare(b.channel_type)),
    modelsByChannel,
  }
  selectedChannel.value = p.channels[0]?.channel_type || ''
  loginNotice.value = ''
  showApiKey.value = false
  diffResult.value = { added: [], removed: [], changed: [] }
  initialSnapshot.value = snapshotForm(form.value)
  showConfig.value = true
}

async function fetchModels() {
  if (!editProvider.value || !selectedChannel.value) return
  const channel = selectedChannel.value
  fetching.value = true
  try {
    const res = await adminRequest(`/providers/${editProvider.value.id}/models/query`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ channel: selectedChannel.value,
        ...(!isSubscription.value ? { api_key: form.value.api_key.trim() } : {}) })
    })
    if (res.ok) {
      const data = await res.json()
      if (selectedChannel.value !== channel) return
      const remote = (data.models || []).map(modelForm)
      diffResult.value = computeDiff(visibleModels.value, remote)
      if (Object.values(diffResult.value).every(group => group.length === 0)) {
        message.info('模型列表已是最新')
      } else {
        showSync.value = true
      }
    } else {
      const err = await res.json()
      message.error(err.error || '获取模型列表失败')
    }
  } catch (error) {
    message.error(errorMessage(error, '获取模型列表失败'))
  } finally {
    fetching.value = false
  }
}

async function openChanges(p: ProviderSummary) {
  changesProvider.value = p
  showChanges.value = true
  changesLoading.value = true
  try {
    const res = await fetch(`${API_BASE}/providers/${p.id}/model-changes`)
    if (res.ok) {
      const data = await res.json()
      changesData.value = (data.channels || []) as ChannelChange[]
    } else {
      message.error('获取上游变更失败')
      changesData.value = []
    }
  } finally {
    changesLoading.value = false
  }
}

// 变更弹窗关闭后刷新卡片列表，让角标清零（baseline 已在打开时由后端落地）
watch(showChanges, (now, prev) => {
  if (prev && !now) loadProviders()
})

function computeDiff(local: ModelForm[], remote: ModelForm[]): DiffResult {
  const norm = (m: ModelForm) => m.model_name.trim() || m.model_id
  const localValid = local.filter(m => m.model_id.trim())
  const localMap = new Map<string, ModelForm>()
  for (const m of localValid) {
    const k = normId(m.model_id)
    if (!localMap.has(k)) localMap.set(k, m)
  }

  const remoteMap = new Map<string, ModelForm>()
  for (const m of remote) {
    const k = normId(m.model_id)
    if (!remoteMap.has(k)) remoteMap.set(k, m)
  }

  const changed: ModelChange[] = []
  const added: DiffItem[] = []
  const removed: DiffItem[] = []

  for (const r of remoteMap.values()) {
    const k = normId(r.model_id)
    const l = localMap.get(k)
    if (!l) {
      added.push({ ...r, checked: true })
      continue
    }
    changed.push(...modelChanges(l, r, props.systemOne))
  }

  for (const l of localMap.values()) {
    const k = normId(l.model_id)
    if (!remoteMap.has(k)) {
      removed.push({ model_id: l.model_id, model_name: norm(l), checked: false })
    }
  }

  return { added, removed, changed }
}

function applyDiff() {
  const local = visibleModels.value
  const removedKeys = new Set(diffResult.value.removed.filter(r => r.checked).map(r => normId(r.model_id)))
  const selected = diffResult.value.changed.filter(item => item.checked)
  const patches = new Map<string, Partial<ModelForm>>()
  for (const item of selected) {
    const patch = patches.get(item.model_id) ?? {}
    Object.assign(patch, { [item.field]: item.after })
    patches.set(item.model_id, patch)
  }
  const result = local.filter(m => !removedKeys.has(normId(m.model_id)))
    .map(m => ({ ...m, ...patches.get(m.model_id) }))
  const removedCount = local.length - result.length

  let addedCount = 0
  for (const added of diffResult.value.added) {
    if (added.checked) {
      result.push(modelForm(added))
      addedCount++
    }
  }

  form.value.modelsByChannel[selectedChannel.value] = result
  showSync.value = false
  message.success(`已应用 ${addedCount + removedCount + selected.length} 项变更`)
}

function allChecked(arr: { checked: boolean }[]): boolean { return arr.length > 0 && arr.every(m => m.checked) }
function someChecked(arr: { checked: boolean }[]): boolean { return arr.some(m => m.checked) && !arr.every(m => m.checked) }
function toggleAll(arr: { checked: boolean }[], v: boolean) { arr.forEach(m => { m.checked = v }) }
function addModelRow() { (form.value.modelsByChannel[selectedChannel.value] ||= []).push({ model_id: '', model_name: '' }) }
function removeModelRow(index: number) { form.value.modelsByChannel[selectedChannel.value].splice(index, 1) }

function closeConfig() {
  void cancelLogin()
  showConfig.value = false
  showCloseConfirm.value = false
  showApiKey.value = false
}

function requestCloseConfig() {
  if (isDirty.value) {
    showCloseConfirm.value = true
    return
  }
  closeConfig()
}

function confirmCloseConfig() {
  closeConfig()
}

async function handleSave() {
  if (!editProvider.value || saving.value) return
  saving.value = true
  try {
    const body = {
      ...(!isSubscription.value ? { api_key: form.value.api_key } : {}),
      ...(supportsWorkspace.value ? { workspace_id: form.value.workspace_id.trim() } : {}),
      is_enabled: form.value.is_enabled,
      channels: form.value.channels.map(c => ({ channel_type: c.channel_type, base_url: c.base_url, is_enabled: c.is_enabled })),
      models: flattenModels(form.value)
    }
    await adminRequest(`/providers/${editProvider.value.id}`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    })
    message.success('保存成功')
    initialSnapshot.value = snapshotForm(form.value)
    closeConfig()
    await loadProviders()
  } catch (error) { message.error(errorMessage(error, '保存失败')) }
  finally { saving.value = false }
}

async function quickToggle(p: ProviderSummary, enabled: boolean) {
  if (togglingProviders.value.has(p.id)) return
  togglingProviders.value.add(p.id)
  try {
    const detail = await (await adminRequest(`/providers/${p.id}`)).json()
    const body = {
      ...(detail.access_type !== 'subscription' ? { api_key: detail.api_key || '' } : {}),
      is_enabled: enabled,
      channels: detail.channels.map((c: ChannelInfo) => ({ channel_type: c.channel_type, base_url: c.base_url, is_enabled: c.is_enabled })),
      models: (detail.models || []).map((m: any) => ({ channel_type: m.channel_type, ...modelForm(m) }))
    }
    await adminRequest(`/providers/${p.id}`, {
      method: 'PUT', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    })
    await loadProviders()
  } catch (error) { message.error(errorMessage(error, '更新失败')) }
  finally { togglingProviders.value.delete(p.id) }
}

onMounted(() => {
  loadProviders()
})
</script>

<style scoped>
.access-badge { padding: 1px 6px; border: 1px solid var(--mb-border); border-radius: 5px; color: var(--mb-text-2); }
.subscription-auth { display: flex; flex-direction: column; gap: 10px; }
.subscription-auth p { margin: 0; }
.login-progress { display: flex; flex-direction: column; gap: 10px; padding: 12px; border-radius: 8px; background: var(--mb-surface-inset); }
.login-progress a { color: var(--mb-success-d); }
.auth-error { color: var(--mb-warning); font-size: 12px; }
.quota-cost { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
.quota-cost-label { font-size: 10px; color: var(--mb-text-3); }
/* editorial catalog atmosphere: faint graph-paper dots on the page field */
.providers {
  background-image: radial-gradient(circle at 1px 1px, var(--mb-grid-dot) 1px, transparent 1px);
  background-size: 24px 24px;
}

/* ---- page masthead ---- */
.page-header { margin-bottom: 26px; }
.page-header-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 14px; }
.page-title { font-size: 30px; font-weight: 600; color: var(--mb-text-1); margin: 0; letter-spacing: -0.02em; line-height: 1; }
.page-count { font-size: 11px; font-weight: 600; color: var(--mb-text-3); letter-spacing: 0.08em; padding: 3px 9px; border: 1px solid var(--mb-border); border-radius: 999px; background: var(--mb-surface-inset); transform: translateY(-2px); }
.page-subtitle { margin: 8px 0 0; color: var(--mb-text-3); font-size: 13px; }

/* ---- catalog grid ---- */
.provider-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 300px), 1fr)); gap: 16px; align-items: stretch; }

/* ---- status groups ---- */
/* 组名只留给 aria：状态本身卡片上已有（状态点/在线-停用文字/警告图标），
   分区靠 hairline 表达。没有这条线时，一行刚好排满的组和换行无法区分。 */
.file-example { padding: 14px; background: var(--mb-bg); border-radius: 8px; overflow-x: auto; font-size: 13px; }
.provider-groups { display: flex; flex-direction: column; gap: 26px; }
.provider-group + .provider-group::before {
  content: ''; display: block; height: 1px; margin-bottom: 26px;
  background: linear-gradient(90deg, var(--mb-divider) 0%, transparent 92%);
}

/* ---- provider card ---- */
.provider-card {
  --max-opacity: 1;
  display: flex; flex-direction: column;
  background: var(--mb-surface);
  border: 1px solid var(--mb-border);
  border-radius: 16px;
  min-height: 245px;
  box-shadow: var(--mb-shadow-1);
  cursor: pointer;
  overflow: hidden;
  opacity: var(--max-opacity);
  transition: box-shadow 0.22s ease, border-color 0.22s ease, transform 0.22s ease, background-color 0.2s ease;
  animation: card-rise 0.5s cubic-bezier(0.2, 0.7, 0.2, 1) both;
  animation-delay: calc(var(--i, 0) * 45ms);
}
.provider-card:hover { border-color: rgba(34,197,94,0.45); box-shadow: var(--mb-shadow-2); transform: translateY(-2px); }
.provider-card:focus-visible { outline: 2px solid rgba(34,197,94,0.5); outline-offset: 2px; }
.provider-card.disabled .card-name { color: var(--mb-text-2); }
.provider-card.config-error { cursor: default; border-color: rgba(245,158,11,0.35); }
.provider-card.config-error:hover { transform: none; border-color: rgba(245,158,11,0.45); box-shadow: var(--mb-shadow-1); }
.quota-error { display: inline-flex; align-items: center; color: var(--mb-warning); cursor: help; }
.sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0,0,0,0); white-space: nowrap; border: 0; }
.provider-card.disabled:hover { border-color: rgba(245,158,11,0.28); }

/* entrance animates `translate` + `opacity`; hover uses `transform` so the filled keyframe never pins it */
@keyframes card-rise {
  from { opacity: 0; translate: 0 10px; }
  to   { opacity: var(--max-opacity); translate: 0 0; }
}

.card-hero { display: flex; align-items: center; gap: 12px; padding: 22px 20px 17px; }
.card-hero > .n-switch { flex-shrink: 0; }
.card-icon-well { flex-shrink: 0; width: 42px; height: 42px; border: 1px solid var(--mb-border); box-sizing: border-box; border-radius: 12px; background: #F1F5F9; display: flex; align-items: center; justify-content: center; overflow: hidden; }
.card-icon { width: 27px; height: 27px; object-fit: contain; }
.card-icon-fallback { font-size: 18px; font-weight: 600; color: var(--mb-text-2); line-height: 1; }
.card-hero-text { min-width: 0; flex: 1; }
.console-link { display: inline-flex; align-items: center; gap: 8px; flex-shrink: 0; font-size: 11px; color: var(--mb-text-2); text-decoration: none; padding: 5px 0; }
.console-link:hover { color: var(--mb-success-d); }
.console-link:focus-visible { outline: 2px solid var(--mb-success); outline-offset: 2px; border-radius: 2px; }
.card-name { font-size: 16px; font-weight: 600; color: var(--mb-text-1); letter-spacing: -0.01em; margin: 0; line-height: 1.2; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.card-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-top: 7px; font-size: 11px; color: var(--mb-text-3); }
.card-status-dot { width: 6px; height: 6px; border-radius: 50%; background: var(--mb-muted); flex-shrink: 0; box-shadow: none; animation: none; }
.card-status-dot.on { background: var(--mb-success); box-shadow: 0 0 0 3px var(--mb-tint-green); }
.status-word { font-weight: 600; color: var(--mb-text-2); }
.provider-card.disabled .status-word { color: var(--mb-text-3); }
.meta-sep { color: var(--mb-muted); }

/* 通道数量按行对齐；底栏随卡片高度对齐，避免通道较少时操作入口上浮。 */
.card-channels { display: flex; flex-direction: column; flex: 1; padding: 0 20px 18px; }
.channel-row { display: flex; align-items: center; gap: 9px; padding: 7px 10px; border-radius: 7px; }
.channel-row:nth-child(odd) { background: var(--mb-surface-inset); }
.ch-dot { width: 4px; height: 4px; border-radius: 50%; background: var(--mb-muted); flex-shrink: 0; box-sizing: border-box; }
.ch-dot.on { background: var(--mb-success); }
.channel-row.off .ch-dot { background: transparent; border: 1px solid var(--mb-text-3); }
.ch-label { flex: 1; min-width: 0; font-size: 11px; font-weight: 500; color: var(--mb-text-2); letter-spacing: 0.02em; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.ch-count { min-width: 25px; box-sizing: border-box; text-align: center; border-radius: 5px; padding: 2px 5px; font-size: 11px; font-weight: 500; color: var(--mb-text-2); background: var(--mb-item-hover); flex-shrink: 0; font-variant-numeric: tabular-nums; }
.channel-row.off .ch-label, .channel-row.off .ch-count { color: var(--mb-text-3); }
.card-footer { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px 12px; min-height: 49px; box-sizing: border-box; padding: 10px 20px; border-top: 1px solid var(--mb-divider); }
.card-config-hint { margin-left: auto; font-size: 11px; color: var(--mb-text-3); }

.provider-empty { display: flex; flex-direction: column; align-items: center; gap: 10px; padding: 56px 0; }
.empty-mark { font-size: 30px; color: var(--mb-muted); line-height: 1; }
.provider-empty p { margin: 0; color: var(--mb-text-3); font-size: 13px; }

@keyframes dot-pulse { 0%, 100% { box-shadow: 0 0 6px rgba(34,197,94,0.4); } 50% { box-shadow: 0 0 10px rgba(34,197,94,0.65); } }

.config-modal { --n-title-text-color: var(--mb-text-1); }
.modal-header-hero { display: flex; align-items: center; gap: 10px; }
.modal-header-hero .card-icon-well { border: 0; width: 30px; height: 30px; border-radius: 7px; background: transparent; }
.modal-header-hero .card-icon { width: 19px; height: 19px; }
.modal-header-hero .card-icon-fallback { font-size: 15px; }
.modal-header-name { font-size: 18px; font-weight: 600; color: var(--mb-text-1); letter-spacing: -0.01em; line-height: 1.2; }
.modal-header-suffix { font-size: 13px; color: var(--mb-text-3); }
.config-shell { display: flex; flex-direction: column; gap: 16px; }
.config-block { border: 1px solid var(--mb-divider); border-radius: 12px; background: var(--mb-surface); padding: 16px; margin-top: 16px; }
.block-header { display: flex; justify-content: space-between; align-items: flex-start; gap: 12px; margin-bottom: 12px; }
.model-block-header { align-items: center; }
.section-label { display: flex; align-items: center; gap: 8px; font-family: 'JetBrains Mono', monospace; font-size: 12px; font-weight: 600; color: var(--mb-text-3); text-transform: uppercase; letter-spacing: 0.06em; margin-bottom: 4px; }
.api-key-row { width: 100%; }
.api-key-input { width: 100%; }
.api-key-visibility-btn { display: inline-flex; align-items: center; justify-content: center; border: 0; background: transparent; padding: 0; color: var(--mb-text-3); cursor: pointer; }
.api-key-visibility-btn:hover { color: var(--mb-success-d); }
.sync-btn { font-size: 12px; background-color: var(--mb-surface-inset) !important; }
.channel-row-card { display: flex; align-items: center; justify-content: space-between; gap: 12px; border: 1px solid var(--mb-divider); border-radius: 10px; background: var(--mb-surface); padding: 10px 12px; margin-bottom: 8px; }
.channel-row-main { display: flex; align-items: center; gap: 10px; flex: 1; min-width: 0; }
.channel-type-label { font-size: 12px; width: 120px; flex-shrink: 0; color: var(--mb-text-2); }
.channel-url-input { flex: 1; }
.channel-tabs { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; }
.channel-tab { display: inline-flex; align-items: center; gap: 8px; font-size: 12px; padding: 5px 12px; background: var(--mb-surface); border: 1px solid var(--mb-divider); border-radius: 8px; color: var(--mb-text-2); cursor: pointer; transition: border-color 0.15s, color 0.15s, background 0.15s; }
.channel-tab:hover { border-color: rgba(34,197,94, 0.4); color: var(--mb-success-d); }
.channel-tab.active { border-color: var(--mb-success); color: var(--mb-success-d); background: var(--mb-surface-inset); }
.channel-tab.off { opacity: 0.5; }
.channel-tab-count { font-size: 10px; background: var(--mb-surface-inset); border-radius: 6px; padding: 1px 6px; color: var(--mb-text-3); }
.channel-tab.active .channel-tab-count { background: var(--mb-tint-green); color: var(--mb-success-d); }
.model-toolbar { display: flex; justify-content: space-between; align-items: center; gap: 12px; margin-bottom: 10px; }
.model-count-tip { font-size: 12px; color: var(--mb-text-3); }
.sync-tip { color: var(--mb-text-3); font-size: 12px; }
.model-table { border: 1px solid var(--mb-divider); border-radius: 10px; background: var(--mb-surface); overflow: hidden; }
.model-table-header { display: grid; grid-template-columns: 180px minmax(0, 1fr) 76px; gap: 8px; padding: 10px 12px; background: var(--mb-surface-inset); color: var(--mb-text-3); font-size: 11px; text-transform: uppercase; letter-spacing: 0.06em; }
.model-list { max-height: 280px; overflow-y: auto; padding: 8px; }
.model-row { display: grid; grid-template-columns: 180px minmax(0, 1fr) 76px; gap: 8px; align-items: center; margin-bottom: 8px; }
@media (min-width: 781px) {
  .with-limits .model-table-header, .with-limits .model-row {
    grid-template-columns: minmax(0, 1fr) minmax(0, 1.2fr) 120px 130px 60px;
  }
}
.model-row:last-child { margin-bottom: 0; }
.model-id-input { width: 100%; flex-shrink: 0; }
.model-name-input { flex: 1; }
.remove-btn { width: 100%; }
.add-model-toolbar-btn { border-radius: 8px; }
.model-empty { padding: 28px 12px; color: var(--mb-text-3); text-align: center; font-size: 13px; }
.dirty-tip { font-size: 12px; color: var(--mb-text-3); }
.dirty-tip.active { color: var(--mb-warning); }

.sync-modal { --n-title-text-color: var(--mb-text-1); }
.confirm-modal { --n-title-text-color: var(--mb-text-1); }
.confirm-body { color: var(--mb-text-2); font-size: 14px; line-height: 1.6; }
.confirm-close-btn {
  /* !important 覆盖 Naive NButton default type 的 inline `--n-color: initial`，否则 scoped 选择器优先级不够 */
  --n-color: #EF4444 !important;
  --n-color-hover: #EF4444 !important;
  --n-color-pressed: #EF4444 !important;
  --n-border: 1px solid #EF4444 !important;
  --n-border-hover: 1px solid #EF4444 !important;
  --n-border-pressed: 1px solid #EF4444 !important;
  --n-text-color: #FFFFFF !important;
  --n-text-color-hover: #FFFFFF !important;
  --n-text-color-pressed: #FFFFFF !important;
}
.diff-section { margin-bottom: 16px; }
.diff-section:last-child { margin-bottom: 0; }
.diff-group-label { display: flex; align-items: center; gap: 6px; font-family: 'JetBrains Mono', monospace; font-size: 12px; font-weight: 600; margin-bottom: 8px; }
.diff-group-label.added { color: var(--mb-success-d); }
.diff-group-label.removed { color: var(--mb-error); }
.diff-group-label.changed { color: var(--mb-warning); }
.model-change { overflow-wrap: anywhere; }
.added-models {
  --columns: 16px minmax(0, 1fr);
  border: 1px solid var(--mb-divider);
  border-radius: 10px;
  overflow: hidden;
}
.added-models.with-capacity { --columns: 16px minmax(0, 1fr) clamp(68px, 15vw, 104px) clamp(64px, 14vw, 96px); }
.added-models > .diff-row, .added-models > .diff-group-label {
  display: grid;
  grid-template-columns: var(--columns);
  gap: clamp(4px, 1.5vw, 12px);
  padding: 9px clamp(6px, 2vw, 14px);
  margin: 0;
}
.added-models .diff-group-label { background: var(--mb-surface-inset); }
.added-models .diff-row { border-top: 1px solid var(--mb-divider); }
.added-models .diff-row:hover { background: var(--mb-surface-inset); }
.added-id { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.capacity { text-align: right; font-variant-numeric: tabular-nums; }
.diff-group-label .capacity, .capacity.unknown { color: var(--mb-text-2); font-size: 12px; }
.capacity.unknown { color: var(--mb-text-3); }
.diff-row { display: flex; align-items: center; gap: 8px; padding: 3px 0; font-size: 13px; }

.card-quota {
  margin-left: auto; min-width: 0; max-width: 100%;
  display: flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: 8px;
}
.quota-value {
  font-size: 12px; font-weight: 500; color: var(--mb-text-2);
  font-variant-numeric: tabular-nums;
  min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.quota-value.neg { color: var(--mb-error); }
.quota-value.pos { color: var(--mb-success-d); }
.quota-value.err { color: var(--mb-warning); cursor: help; }
.quota-value.empty { color: var(--mb-text-3); }

/* 配额窗口小徽章：与 channel-tab-count 同族（inset 底 + 次要色），hot=用量≥80% 转琥珀 */
.quota-plan { display: inline-flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: 4px; min-width: 0; }
.plan-chip {
  font-size: 10px; padding: 1px 6px; border-radius: 6px;
  background: var(--mb-surface-inset); color: var(--mb-text-3);
  font-variant-numeric: tabular-nums;
}
.plan-chip.hot { background: var(--mb-tint-amber); color: var(--mb-warning); }

.quota-refresh {
  flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center;
  width: 20px; height: 20px; margin: 0;
  border: 0; border-radius: 6px; background: transparent;
  color: var(--mb-text-3); cursor: pointer;
  transition: color 0.15s ease, background-color 0.15s ease;
}
.quota-refresh:hover:not(:disabled) { color: var(--mb-success-d); background: var(--mb-tint-green); }
.quota-refresh:focus-visible { outline: 2px solid rgba(34,197,94,0.5); outline-offset: 1px; }
.quota-refresh:disabled { cursor: default; color: var(--mb-success-d); }
.quota-refresh.spinning svg { animation: quota-spin 0.9s linear infinite; }

@keyframes quota-spin { to { rotate: 360deg; } }

/* ---- drift badge + changes modal ---- */
.drift-badge { display: inline-flex; gap: 5px; align-items: center; padding: 1px 7px; border-radius: 999px; background: var(--mb-surface-inset); border: 1px solid var(--mb-tint-green); font-size: 10px; font-weight: 600; cursor: pointer; line-height: 1.5; transition: background 0.15s; }
.drift-badge:hover { background: var(--mb-tint-green); }
.drift-badge:focus-visible { outline: 2px solid rgba(34,197,94,0.5); outline-offset: 1px; }
.d-add { color: var(--mb-success-d); }
.d-rem { color: var(--mb-error); }
.changes-modal { --n-title-text-color: var(--mb-text-1); }
.changes-empty { color: var(--mb-text-3); text-align: center; padding: 24px 0; font-size: 13px; }
.changes-channel { border: 1px solid var(--mb-divider); border-radius: 10px; padding: 10px 12px; margin-bottom: 10px; }
.changes-channel:last-child { margin-bottom: 0; }
.changes-channel-label { font-size: 11px; font-weight: 600; color: var(--mb-text-3); text-transform: uppercase; letter-spacing: 0.06em; margin-bottom: 8px; }
.changes-group { margin-bottom: 8px; }
.changes-group:last-child { margin-bottom: 0; }
.changes-group-label { display: block; font-size: 12px; font-weight: 600; margin-bottom: 4px; }
.changes-group.added .changes-group-label { color: var(--mb-success-d); }
.changes-group.removed .changes-group-label { color: var(--mb-error); }
.changes-row { font-size: 13px; color: var(--mb-text-2); padding: 2px 0 2px 12px; }

@media (prefers-reduced-motion: reduce) {
  .provider-card { animation: none; transition: none; }
  .provider-card:hover { transform: none; }
}

@media (max-width: 780px) {
  .model-table-header,
  .model-row {
    grid-template-columns: 1fr;
  }

  .model-table-header {
    display: none;
  }

  .remove-btn {
    width: auto;
    justify-self: end;
  }
}
</style>
