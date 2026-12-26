import type {
  InputProps,
  InputNumberProps,
  ComponentSize,
  RadioGroupProps,
  DividerProps,
  FormItemProps as ElFormItemProps,
  FormProps as ElFormProps,
  SelectProps
} from 'element-plus'
import type { CSSProperties } from 'vue'

export interface PlaceholderModel {
  placeholder?: string
}

export enum ComponentNameEnum {
  RADIO_GROUP = 'RadioGroup',
  INPUT = 'Input',
  INPUT_NUMBER = 'InputNumber',
  INPUT_PASSWORD = 'InputPassword',
  SELECT = 'Select',
  DIVIDER = 'Divider'
}

export type ComponentName = `${ComponentNameEnum}`

export interface InputPasswordComponentProps {
  strength?: boolean
  style?: CSSProperties
}

export interface InputComponentProps extends Partial<InputProps> {
  rows?: number
  on?: {
    blur?: (event: FocusEvent) => void
    focus?: (event: FocusEvent) => void
    change?: (value: string | number) => void
    clear?: () => void
    input?: (value: string | number) => void
  }
  slots?: {
    prefix?: (...args: any[]) => JSX.Element | null
    suffix?: (...args: any[]) => JSX.Element | null
    prepend?: (...args: any[]) => JSX.Element | null
    append?: (...args: any[]) => JSX.Element | null
  }
  style?: CSSProperties
}

export interface InputNumberComponentProps extends Partial<InputNumberProps> {
  on?: {
    change?: (currentValue: number, oldValue: number) => void
    blur?: (event: FocusEvent) => void
    focus?: (event: FocusEvent) => void
  }
  style?: CSSProperties
}

export interface SelectOption {
  label?: string
  disabled?: boolean
  value?: any
  key?: string | number
  options?: SelectOption[]
  [key: string]: any
}

export interface SelectComponentProps extends Omit<Partial<SelectProps>, 'options'> {
  /**
   * 数据源的字段别名
   */
  props?: {
    key?: string
    value?: string
    label?: string
    children?: string
  }
  on?: {
    change?: (value: string | number | boolean | Object) => void
    visibleChange?: (visible: boolean) => void
    removeTag?: (tag: any) => void
    clear?: () => void
    blur?: (event: FocusEvent) => void
    focus?: (event: FocusEvent) => void
  }
  slots?: {
    default?: (options: SelectOption[]) => JSX.Element[] | null
    optionGroupDefault?: (item: SelectOption) => JSX.Element
    optionDefault?: (option: SelectOption) => JSX.Element | null
    prefix?: (...args: any[]) => JSX.Element | null
    empty?: (...args: any[]) => JSX.Element | null
  }
  options?: SelectOption[]
  style?: CSSProperties
}

export interface RadioOption {
  label?: string
  value?: string | number | boolean
  disabled?: boolean
  border?: boolean
  size?: ComponentSize
  name?: string
  [key: string]: any
}
export interface RadioGroupComponentProps extends Partial<RadioGroupProps> {
  options?: RadioOption[]
  /**
   * 数据源的字段别名
   */
  props?: {
    label?: string
    value?: string
    disabled?: string
  }
  on?: {
    change?: (value: string | number | boolean) => void
  }
  slots?: {
    default?: (...args: any[]) => JSX.Element[] | null
  }
  style?: CSSProperties
}

export interface DividerComponentProps extends Partial<DividerProps> {
  on?: {
    change?: (value: number) => void
    input?: (value: number) => void
  }
  style?: CSSProperties
}

export interface ColProps {
  span?: number
  xs?: number
  sm?: number
  md?: number
  lg?: number
  xl?: number
  tag?: string
}

export interface FormSetProps {
  field: string
  path: string
  value: any
}

export interface FormItemProps extends Partial<ElFormItemProps> {
  style?: CSSProperties
  slots?: {
    default?: (...args: any[]) => JSX.Element | null
    label?: (...args: any[]) => JSX.Element | null
    error?: (...args: any[]) => JSX.Element | null
  }
}

export interface FormSchema {
  /**
   * 唯一标识
   */
  field: string

  /**
   * 标题
   */
  label?: string

  /**
   * col组件属性
   */
  colProps?: ColProps

  /**
   * 表单组件属性，具体可以查看element-plus文档
   */
  componentProps?: Recordable

  /**
   * formItem组件属性，具体可以查看element-plus文档
   */
  formItemProps?: FormItemProps

  /**
   * 渲染的组件名称
   */
  component?: ComponentName

  /**
   * 初始值
   */
  value?: any

  /**
   * 是否隐藏，如果为true，会连同值一同删除，类似v-if
   */
  remove?: boolean

  /**
   * 样式隐藏，不会把值一同删掉，类似v-show
   */
  hidden?: boolean

  /**
   * @returns 远程加载下拉项
   */
  optionApi?: any
}

export interface FormProps extends Partial<ElFormProps> {
  schema?: FormSchema[]
  isCol?: boolean
  model?: Recordable
  autoSetPlaceholder?: boolean
  isCustom?: boolean
  [key: string]: any
}
