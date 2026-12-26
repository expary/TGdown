import type { Component } from 'vue'
import { ElDivider, ElInput, ElInputNumber, ElRadioGroup, ElSelect } from 'element-plus'
import { InputPassword } from '@/components/InputPassword'
import type { ComponentName } from '../types'

export const componentMap: Recordable<Component, ComponentName> = {
  RadioGroup: ElRadioGroup,
  Input: ElInput,
  InputNumber: ElInputNumber,
  InputPassword,
  Select: ElSelect,
  Divider: ElDivider
}
