export interface ModelForm {
  model_id: string
  model_name: string
  context_length?: number | null
  max_output_tokens?: number | null
}

export const fieldLabels = { model_name: '展示名', context_length: '上下文', max_output_tokens: '最大输出' }

export interface ModelChange {
  model_id: string
  field: keyof typeof fieldLabels
  before: string | number | null
  after: string | number
  checked: boolean
}

export function modelChanges(local: ModelForm, remote: ModelForm, systemOne = false): ModelChange[] {
  const changes: ModelChange[] = []
  for (const field of ['model_name', 'context_length', 'max_output_tokens'] as const) {
    if (systemOne && field !== 'model_name') continue
    const before = field === 'model_name' ? local.model_name.trim() || local.model_id : local[field] ?? null
    const after = remote[field]
    if (after != null && before !== after) {
      changes.push({ model_id: local.model_id, field, before, after, checked: false })
    }
  }
  return changes
}
